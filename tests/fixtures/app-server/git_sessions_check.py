"""Live session annotations and navigation in a real Git history terminal."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
from pty_support import Terminal, fixture_daemon

binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-git-sessions-') as tmp:
    home = Path(tmp)
    fixture_daemon(home)
    project = home / 'project'
    linked = home / 'listed'
    project.mkdir()
    real_git = shutil.which('git')
    env = {**os.environ, 'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1'}
    def git(*args):
        subprocess.run([real_git, '-C', str(project), *args], env=env, check=True, capture_output=True)
    git('init', '-q')
    git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', 'commit', '--allow-empty', '-qm', 'Earlier commit', '-m', 'Earlier details marker')
    git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', 'commit', '--allow-empty', '-qm', 'Session anchor')
    git('worktree', 'add', '-qb', 'feature', str(linked))
    fake = home / 'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)
    def settings(status):
        staging = home / 'fake.tmp'
        staging.write_text(json.dumps({'live_enabled': True, 'live_threads': {'first': status}, 'read_cwd': str(linked)}))
        staging.replace(home / 'fake.json')
    settings({'type': 'active', 'activeFlags': []})
    # Count graph reads to ensure provider changes do not reload Git geometry.
    wrapper_dir = home / 'bin'
    wrapper_dir.mkdir()
    wrapper = wrapper_dir / 'git'
    wrapper.write_text("#!/usr/bin/env python3\nimport os, sys\nfrom pathlib import Path\nif 'log' in sys.argv[1:]:\n    with Path(os.environ['GIT_READ_LOG']).open('a') as f: f.write('log\\n')\nos.execv(os.environ['REAL_GIT'], [os.environ['REAL_GIT'], *sys.argv[1:]])\n")
    wrapper.chmod(0o755)
    env.update(PATH=str(wrapper_dir) + os.pathsep + env['PATH'], REAL_GIT=real_git, GIT_READ_LOG=str(home/'git-reads'))
    t = Terminal([binary, '--codex-home', tmp, '--codex-bin', str(fake), str(linked)], env)
    def details_show_subject(subject):
        cols = t.dimensions[1]
        for row in range(t.dimensions[0]):
            line = t.line(row, 0, cols)
            if 'Commit information' in line:
                return subject in t.line(row + 2, line.index('Commit information'), cols)
        return False

    def select_session_anchor():
        # The cached graph can show focus while navigation is still blocked.
        # Wait for Home's actual selection before opening the action menu.
        deadline = time.monotonic() + 15
        while True:
            t.send(b'\x1b[H')
            try:
                t.expect_selected_commit('Session anchor', timeout=.5)
                return
            except AssertionError:
                if time.monotonic() >= deadline:
                    raise

    def select_first_session():
        select_session_anchor()
        for _ in range(6):
            t.send(b'\x1b[B')
            try:
                t.wait(lambda: any('> ' in t.line(row) and 'Task first' in t.line(row)
                                   for row in range(t.dimensions[0])), timeout=.5)
                return
            except AssertionError:
                pass
        raise AssertionError('Could not select the annotated session')

    try:
        t.expect('Search')
        t.resize(40, 119)
        t.workspace_tab('Git')
        t.expect('Running · Task first')
        t.expect('Session anchor')
        t.expect_action('Select worktree folder')
        t.expect_focus('Git Worktrees')
        t.expect('No file changes in this commit.')
        t.expect_action('Restore Git panel', present=False)
        t.expect_action('Full-screen Git', present=False)
        assert 'Exit zoom' not in t.text()
        t.send(b'\t')
        t.expect_focus('Commit information')
        t.send(b'2')
        t.expect('No extended commit message.')
        t.send(b'\t\x1b[F')
        t.expect('Earlier details marker')
        t.wait(lambda: details_show_subject('Earlier commit'))
        t.send(b'\t')
        t.expect_focus('Commit information')

        t.resize(26, 63)
        t.expect_focus('Git Worktrees')
        t.wait(lambda: 'Commit information' not in t.text())
        t.expect_selected_commit('Earlier commit')
        t.send(b'i')
        t.expect('╭ Commit information')
        t.expect('No file changes in this commit.')
        t.send(b'\x1b[C')
        t.expect('Earlier details marker')
        t.send(b'3')
        t.expect('None · root commit')
        t.send(b'\x1b')
        t.wait(lambda: '╭ Commit information' not in t.text())
        t.expect_selected_commit('Earlier commit')

        t.resize(40, 119)
        t.expect_focus('Git Worktrees')
        t.wait(lambda: details_show_subject('Earlier commit'))
        t.send(b'\t3')
        t.expect('COMMITTER')
        t.send(b'\t\x1b[H')
        t.wait(lambda: details_show_subject('Session anchor'))
        t.expect('COMMITTER')
        for rows, cols in [(50, 180), (30, 90), (40, 119)]:
            t.resize(rows, cols)
            t.expect_focus('Git Worktrees')
            t.expect('Commit information')
            assert 'Type to filter' not in t.line(t.workspace_header()[0] + 1)
        for tab in [b'\t', b'\x1b[Z']:
            t.send(tab)
            t.expect_focus('Commit information')
            t.send(tab)
            t.expect_focus('Git Worktrees')
        select_first_session()
        t.expect_action('Open session')
        t.wait(lambda: details_show_subject('Session anchor'))
        assert 'Select a commit to view details' not in t.text()
        settled = time.monotonic() + 1
        t.wait(lambda: time.monotonic() >= settled)
        count = (home/'git-reads').read_text()
        settings({'type': 'active', 'activeFlags': ['waitingOnUserInput']})
        t.expect('Input · Task first')
        t.expect_action('Open session')
        assert (home/'git-reads').read_text() == count, (count, (home/'git-reads').read_text())
        t.send(b'\x1b[15~')  # Inspect the checkout preview before opening the session.
        t.expect('Set up preview')
        t.send(b'\x1b')
        t.wait(lambda: 'Set up preview' not in t.text())
        t.send(b'\r')
        t.wait(lambda: (home/'launch.json').exists())
        launch = json.loads((home/'launch.json').read_text())
        assert launch['args'] == ['resume', '--cd', str(linked), '-c',
                                  'tui.terminal_title=["session-id"]', '--remote', 'unix://', '--', 'first'], launch
        assert launch['cwd'] == str(linked) and launch['foreground'], launch
        t.expect('FAKE CODING SESSION')
        assert json.loads((home/'launch.json').read_text())['pid'] == launch['pid']
        # Reopen the Workspace over the same live child and restore terminal input.
        t.send(b'\x1b3')
        t.expect('Git Worktrees')
        t.wait(t.workspace_visible)
        t.send(b'\x1b3')
        t.expect_focus('Git Worktrees')
        t.send(b'\x1b')
        t.wait(lambda: not t.workspace_visible())
        t.expect('FAKE CODING SESSION')
        assert json.loads((home/'launch.json').read_text())['pid'] == launch['pid']
        t.send(b'x')
        t.expect('Task exited: Success')
        t.workspace_tab('Search')
        t.inspect('ID: first')
        t.workspace_tab('Git')
        select_session_anchor()
        t.expect_action('Select worktree folder')
        select_first_session()
        t.expect_action('Open session')
        settings({'type': 'notLoaded'})
        # This fixture has one annotated session; wait for its connector regardless of status.
        t.wait(lambda: '└─ ' not in t.text())
        select_session_anchor()
        t.expect_action('Select worktree folder')
        settings({'type': 'idle'})
        t.wait(lambda: any(f'{status} · Task first' in t.text()
                           for status in ('Idle', 'Finished')))
        t.finish()
        print('Git live sessions, direct resume, disappearance, and cached graph: passed')
    finally:
        t.close()
