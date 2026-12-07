"""Git-specific Linux PTY acceptance using isolated repositories and owned processes."""
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import termios
from pty_support import Terminal, fixture_daemon

binary = str(Path(sys.argv[1]).resolve())
real_git = shutil.which('git')
fake = Path(__file__).with_name('fake.py').resolve()


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False


def run_case(operation=None, action='walkthrough'):
    with tempfile.TemporaryDirectory(prefix='tracr-git-pty-') as directory:
        home = Path(directory)
        project = home / 'project'
        linked = home / 'listed'
        project.mkdir()
        env = {**os.environ, 'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1'}
        def git(*args):
            subprocess.run([real_git, '-C', str(project), *args], env=env,
                           check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        git('init', '-q')
        main_branch = subprocess.check_output([real_git, '-C', str(project), 'symbolic-ref', '--short', 'HEAD'], env=env).decode().strip()
        git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
            'commit', '--allow-empty', '-qm', 'Lifecycle root')
        if action in ('progressive', 'expansion-quit', 'follow'):
            for i in range(300):
                git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
                    'commit', '--allow-empty', '-qm', f'History {i:03}')
        if action == 'presentation':
            git('checkout', '-qb', 'side')
            git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', 'commit', '--allow-empty', '-qm', 'Side commit')
            git('checkout', '-q', main_branch)
            git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', 'commit', '--allow-empty', '-qm', 'Main commit')
            git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', 'merge', '--no-ff', '-qm', 'Presentation merge ' + '界' * 100, 'side')
            git('update-ref', 'refs/remotes/origin/main', 'HEAD')
            git('tag', 'light')
            git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', 'tag', '-a', 'release', '-m', 'Release')
        git('worktree', 'add', '-qb', 'feature', str(linked), 'HEAD~200' if action == 'follow' else 'HEAD')
        executable = home / 'fake'
        shutil.copyfile(fake, executable)
        executable.chmod(0o755)
        (home / 'fake.json').write_text(json.dumps({'read_cwd': str(linked)}))
        fixture_daemon(home)
        wrapper_dir = home / 'bin'
        wrapper_dir.mkdir()
        wrapper = wrapper_dir / 'git'
        wrapper.write_text('''#!/usr/bin/env python3
import json, os, signal, sys, time
from pathlib import Path
home = Path(os.environ['GIT_TEST_HOME'])
args = sys.argv[1:]
operation = 'history' if 'log' in args else 'inventory' if 'worktree' in args else 'directory'
if operation == 'history' and (home / 'gate-refresh').exists():
    (home / 'refresh-started').touch()
    while not (home / 'allow-refresh').exists(): time.sleep(.01)
expansion = False
if operation == 'history':
    limit = next(int(arg.split('=', 1)[1]) for arg in args if arg.startswith('--max-count='))
    initial = home / 'initial-history-limit'
    if not initial.exists():
        initial.write_text(str(limit))
    expansion = limit > int(initial.read_text())
if os.environ.get('GIT_TEST_GATE_EXPANSION') == '1' and expansion:
    (home / 'expansion-started').touch()
    while not (home / 'allow-expansion').exists(): time.sleep(.01)
blocked = os.environ.get('GIT_TEST_BLOCK')
if operation == blocked or (blocked == 'expansion' and expansion):
    delayed = os.environ.get('GIT_TEST_DELAY_BLOCK') == '1'
    if not delayed or (home / 'block-after-handoff').exists():
        (home / ('pending-' + str(os.getpid()))).write_text(operation)
        while True: signal.pause()
os.execv(os.environ['GIT_TEST_REAL'], [os.environ['GIT_TEST_REAL'], *args])
''')
        wrapper.chmod(0o755)
        env.update(PATH=str(wrapper_dir) + os.pathsep + env['PATH'],
                   GIT_TEST_HOME=str(home), GIT_TEST_REAL=real_git,
                   GIT_TEST_GATE_EXPANSION='1' if action == 'progressive' else '0',
                   GIT_TEST_BLOCK=operation or '',
                   GIT_TEST_DELAY_BLOCK='1' if action == 'handoff' else '0')
        size = (48, 119) if action in ('presentation', 'follow', 'progressive', 'expansion-quit') else (80, 240)
        config = home / 'config.toml'
        config.write_text('[keybindings]\n"folder.expand" = ["F10"]\n"sessions.refresh" = ["r", "F11"]\n')
        terminal = Terminal([binary, '--config', str(config), '--codex-home', str(home), '--codex-bin', str(executable), str(project if action == 'presentation' else linked)],
                            env, start_tab=None, keep_project_prompt=True, size=size)
        try:
            terminal.wait(terminal.workspace_visible)
            if operation in ('directory', 'inventory') and action != 'handoff':
                # The chooser remains responsive while the initial workspace resolves.
                terminal.expect_focus('Projects')
                terminal.wait(lambda: bool(list(home.glob('pending-*'))))
                terminal.send(b'\x1b2')
                terminal.expect_focus('Projects')
                assert 'Create agent project?' not in terminal.text()
                assert not terminal.mode_focused('Sessions') and '› Git Worktrees' not in terminal.text()
                if action == 'sigterm':
                    terminal.child.send_signal(signal.SIGTERM)
                elif action == 'q':
                    terminal.action('Quit')
                else:
                    terminal.send(b'\x03')
                terminal.wait(lambda: terminal.child.poll() is not None, timeout=5)
                assert terminal.child.returncode == 0
                assert termios.tcgetattr(terminal.slave) == terminal.original
                terminal.wait(lambda: all(not alive(int(p.name.split('-')[1]))
                                          for p in home.glob('pending-*')))
                return
            terminal.expect('Create agent project?')
            terminal.send(b'\t\t')
            terminal.expect('>[ Don’t ask again ]')
            terminal.send(b'\r')
            terminal.wait(lambda: 'Create agent project?' not in terminal.text())
            terminal.workspace_tab('Git')
            if action == 'presentation':
                terminal.expect('[remote: origin/main]')
                terminal.expect('[tag: light]'); terminal.expect('[tag: release]')
                terminal.expect('[HEAD]'); terminal.expect('[⑂ feature]')
                terminal.send(b'l')
                terminal.expect_action('Focus commit details')
                terminal.send(b'r')
                terminal.wait(lambda: 'loading more' not in terminal.text())
                terminal.send(b'f')
                terminal.expect('[HEAD]')
                terminal.expect('[HEAD]'); terminal.expect('[⑂ feature]')
                terminal.expect(f'[⑃ {main_branch}]')
                author = ('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid')
                git('-C', str(linked), *author, 'commit', '--allow-empty', '-qm', 'Feature work')
                git(*author, 'merge', '--no-ff', '-qm', 'Integrate feature', 'feature')
                terminal.send(b'r')
                terminal.expect('[⑃ feature]')
                git('-C', str(linked), *author, 'commit', '--allow-empty', '-qm', 'Reopen feature')
                terminal.send(b'r')
                terminal.expect('[⑂ feature]')
                git('worktree', 'remove', str(linked))
                terminal.send(b'r')
                terminal.expect('[feature]')
                terminal.finish()
                return
            if action == 'follow':
                terminal.expect('[HEAD] History 099'); terminal.expect('[⑂ feature]')
                terminal.send(b'\x1b[A')
                oid = subprocess.check_output([real_git, '-C', str(project), 'rev-parse', 'HEAD~199'], env=env).decode().strip()[:7]
                terminal.expect_selected_commit(subprocess.check_output([real_git, '-C', str(project), 'show', '-s', '--format=%s', oid], env=env).decode().strip())
                (home / 'gate-refresh').touch()
                terminal.send(b'r')
                terminal.wait(lambda: (home / 'refresh-started').exists())
                terminal.expect('loading more')
                (home / 'allow-refresh').touch()
                terminal.wait(lambda: 'loading more' not in terminal.text())
                terminal.expect_selected_commit(subprocess.check_output([real_git, '-C', str(project), 'show', '-s', '--format=%s', oid], env=env).decode().strip())
                terminal.send(b'f')
                terminal.expect('[HEAD]')
                terminal.expect_selected_commit('History 099')
                terminal.workspace_tab('Projects')
                terminal.send(b'\x1b[A')
                terminal.confirm_workspace()
                terminal.workspace_tab('Git')
                terminal.expect('[HEAD] History 299')
                terminal.expect(f'[⑃ {main_branch}]')
                terminal.workspace_tab('Projects')
                checkout_label = '⑂ feature'
                if checkout_label not in terminal.text():
                    terminal.send(b'\x1b[21~')
                terminal.expect(checkout_label)
                row, line = next((y, line) for y, line in terminal.screen_rows.items()
                                 if checkout_label in line)
                col = line.index(checkout_label) + 1
                terminal.send(f'\x1b[<0;{col};{row + 1}M\x1b[<0;{col};{row + 1}m'.encode())
                terminal.wait(lambda: terminal.workspace_header()[1].rstrip().endswith(f'/{home.name}/{linked.name}╮'))
                terminal.confirm_workspace()
                terminal.workspace_tab('Git')
                terminal.expect('[HEAD] History 099')
                terminal.expect('[⑂ feature]')
                terminal.finish()
                return
            if action in ('progressive', 'expansion-quit'):
                terminal.expect('History 299')
                terminal.expect('[HEAD]'); terminal.expect('[⑂ feature]')
                terminal.send(b'\x1b[F')
                if action == 'expansion-quit':
                    terminal.wait(lambda: bool(list(home.glob('pending-*'))))
                else:
                    # The initial limit depends on viewport size during startup.
                    initial_limit = int((home / 'initial-history-limit').read_text())
                    boundary = 300 - initial_limit
                    terminal.expect_selected_commit(f'History {boundary:03}')
                    # Hold the expansion until its loading frame is observed;
                    # fast optimized builds may otherwise finish between frames.
                    terminal.wait(lambda: (home / 'expansion-started').exists())
                    terminal.expect('loading more')
                    (home / 'allow-expansion').touch()
                    terminal.wait(lambda: 'loading more' not in terminal.text())
                    terminal.send(b'\x1b[B')
                    terminal.expect_selected_commit(f'History {boundary - 1:03}')
                    # Wait for the refreshed frame, then check selection by oid.
                    oid = subprocess.check_output([real_git, '-C', str(project), 'rev-parse', f'HEAD~{initial_limit}'], env=env).decode().strip()[:7]
                    (home / 'gate-refresh').touch()
                    terminal.send(b'r')
                    terminal.wait(lambda: (home / 'refresh-started').exists())
                    terminal.expect('loading more')
                    (home / 'allow-refresh').touch()
                    terminal.wait(lambda: 'loading more' not in terminal.text())
                    terminal.expect_selected_commit(subprocess.check_output([real_git, '-C', str(project), 'show', '-s', '--format=%s', oid], env=env).decode().strip())
                terminal.send(b'q')
                terminal.wait(lambda: terminal.child.poll() is not None)
                assert terminal.child.returncode == 0
                assert termios.tcgetattr(terminal.slave) == terminal.original
                terminal.wait(lambda: all(not alive(int(p.name.split('-')[1])) for p in home.glob('pending-*')))
                return
            if not operation:
                terminal.expect('[⑂ feature]')
                terminal.expect('Lifecy')
                terminal.expect_action('Focus commit details')
                terminal.workspace_tab('Sessions')
                terminal.expect_action('Open session')
                terminal.workspace_tab('Git')
                terminal.expect('Lifecy')
                terminal.resize(8, 80)
                terminal.expect('Git')
                terminal.resize(80, 240)
                terminal.expect('Lifecy')
            elif action != 'handoff':
                terminal.wait(lambda: bool(list(home.glob('pending-*'))))
            if action in ('walkthrough', 'handoff'):
                terminal.workspace_tab('Sessions')
                terminal.send(b'first')
                terminal.expect('Task first')
                terminal.send(b'\r')
                terminal.wait(lambda: (home / 'launch.json').exists())
                launch = json.loads((home / 'launch.json').read_text())
                assert launch['cwd'] == str(linked), launch
                assert launch['foreground'], launch
                # Inline sessions keep discovery and filesystem monitoring alive.
                terminal.expect('FAKE CODING SESSION')
                terminal.send(b'\x1b1')
                terminal.workspace_tab('Projects')
                assert os.tcgetpgrp(terminal.master) == terminal.child.pid
                if action == 'walkthrough':
                    # The former checkout remains on disk but leaves the Git workspace.
                    (linked / '.git').unlink()
                    git('worktree', 'prune', '--expire', 'now')
                terminal.send(b'\x1b')
                terminal.wait(lambda: not terminal.workspace_visible())
                terminal.send(b'x')
                terminal.expect('Task exited: Success')
                if action == 'walkthrough':
                    terminal.send(b'\x1b1')
                    terminal.workspace_tab('Projects')
                    terminal.wait(lambda: all(f'─ {mark} feature' not in terminal.text()
                                              for mark in '◇⑂⑃'))
                else:
                    (home / 'block-after-handoff').touch()
                    terminal.send(b'\x1b3')
                    terminal.workspace_tab('Git')
                    terminal.send(b'r')
                    terminal.wait(lambda: bool(list(home.glob('pending-*'))))
                terminal.send(b'\x03')
            elif action == 'sigterm':
                terminal.child.send_signal(signal.SIGTERM)
            else:
                terminal.send(b'q' if action == 'q' else b'\x03')
            terminal.wait(lambda: terminal.child.poll() is not None)
            assert terminal.child.returncode == 0
            assert termios.tcgetattr(terminal.slave) == terminal.original
            terminal.wait(lambda: all(not alive(int(p.name.split('-')[1])) for p in home.glob('pending-*')))
        finally:
            terminal.close()
            # Cleanup is defensive; assertions above must prove application cleanup.
            for record in home.glob('pending-*'):
                pid = int(record.name.split('-')[1])
                if alive(pid):
                    os.kill(pid, signal.SIGKILL)


run_case()
run_case(action='progressive')
run_case(action='follow')
run_case(action='presentation')
run_case(operation='expansion', action='expansion-quit')
for operation in ('directory', 'inventory', 'history'):
    for action in ('q', 'ctrl-c', 'sigterm', 'handoff'):
        try:
            run_case(operation, action)
        except AssertionError as error:
            raise AssertionError(f'{operation} / {action}: {error}') from error
print('Git lifecycle: navigation, return, removal, cancellation and terminal restoration passed')
