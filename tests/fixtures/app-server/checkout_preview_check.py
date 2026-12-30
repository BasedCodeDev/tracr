"""Run a managed checkout preview through the interactive terminal."""
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import tomllib

from pty_support import Terminal, fixture_daemon

F5 = b'\x1b[15~'
EDIT = b'\x1b[15;2~'
F5_REPEAT = b'\x1b[15;1:2~'
F5_RELEASE = b'\x1b[15;1:3~'
ENTER_REPEAT = b'\x1b[13;1:2u'
ENTER_RELEASE = b'\x1b[13;1:3u'


def git(cwd, *args):
    subprocess.run(['git', '-C', str(cwd), *args], check=True, capture_output=True)


def running(pid):
    try:
        return Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()[0] != 'Z'
    except FileNotFoundError:
        return False


binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-checkout-preview-') as directory:
    home = Path(directory)
    main = home / 'main'
    main.mkdir()
    git(main, 'init', '-q')
    (main / 'nested').mkdir()
    (main / 'nested' / 'file').touch()
    (main / '.aiproj').mkdir()
    (main / '.aiproj/launcher').write_text('command = ["python3", "./preview.py", "live"]\n')
    (main / 'preview.py').write_text("""
import json, os, signal, sys, time
from pathlib import Path
mode = sys.argv[1]
signal.signal(signal.SIGTERM, signal.SIG_IGN)
worker = os.fork()
if worker == 0:
    while True:
        time.sleep(1)
record = Path('preview.tmp')
record.write_text(json.dumps(dict(cwd=os.getcwd(), leader=os.getpid(), worker=worker, mode=mode, args=sys.argv[2:])))
record.replace('preview.json')
with Path('launches').open('a') as launches:
    launches.write(mode + '\\n')
if mode == 'fail':
    print('fixture stdout', flush=True)
    print('fixture stderr', file=sys.stderr, flush=True)
    sys.exit(9)
if mode == 'complete':
    while not Path('finish-preview').exists():
        time.sleep(.01)
    sys.exit(0)
while True:
    time.sleep(1)
""")
    git(main, 'add', '.')
    git(main, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.test', 'commit', '-qm', 'Preview fixture')
    checkout = home / 'checkout'
    git(main, 'worktree', 'add', '-qb', 'feature', str(checkout))
    fixture_daemon(home)
    nested = checkout / 'nested'
    fake = home / 'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)

    def settings(status='idle', *, live_threads=None, **options):
        path = home / 'fake.next.json'
        path.write_text(json.dumps(dict(
            db_cwd=str(nested), read_cwd=str(nested), scroll_fixture=True, review_mouse=True,
            attention_terminal_marker=True,
            live_threads=live_threads if live_threads is not None else dict(first=dict(type=status, activeFlags=[])),
            **options,
        )))
        path.replace(home / 'fake.json')

    settings()
    config = home / 'config.toml'
    config.write_text('')
    args = [binary, '--config', str(config), '--codex-home', str(home), '--codex-bin', str(fake), str(nested)]
    record = checkout / 'preview.json'
    command_path = checkout / '.aiproj/launcher'
    clipboard = home / 'clipboard.txt'
    copy = home / 'wl-copy'
    copy.write_text('#!/bin/sh\ncat > "$TRACR_FIXTURE_CLIPBOARD"\n')
    copy.chmod(0o755)

    def preview_cli(*extra, cwd=nested, check=True):
        return subprocess.run(
            [binary, 'preview', 'set', *extra], cwd=cwd, check=check,
            capture_output=True, text=True, env={**os.environ, 'XDG_CONFIG_HOME': str(home / 'xdg')},
        )

    default_config = home / 'xdg' / 'tracr' / 'config.toml'
    shared = command_path.read_bytes()
    default_args = ['python3', './preview.py', 'default']
    result = preview_cli('--', *default_args)
    assert json.loads(result.stdout) == {'worktree': str(checkout), 'command': default_args}
    assert tomllib.loads(default_config.read_text())['preview_overrides'][str(checkout)]['command'] == default_args
    previous = default_config.read_bytes()
    for invalid in ([], ['python3'], ['--', ''], ['--worktree', str(home / 'missing'), '--', 'python3']):
        assert preview_cli(*invalid, check=False).returncode != 0
    malformed = home / 'malformed.toml'
    malformed.write_text('preview_overrides = [')
    result = preview_cli('--config', str(malformed), '--', 'python3', check=False)
    assert result.returncode != 0 and str(malformed) in result.stderr
    assert malformed.read_text() == 'preview_overrides = ['
    assert default_config.read_bytes() == previous
    assert command_path.read_bytes() == shared
    assert not record.exists()

    def open_terminal():
        terminal = Terminal(args)
        terminal.inspect('ID: first')
        terminal.send(b'\r')
        terminal.expect('F5 Preview')
        return terminal

    def preview_moment(terminal, mode):
        terminal.wait(lambda: record.exists() and json.loads(record.read_text())['mode'] == mode)
        result = json.loads(record.read_text())
        assert result['cwd'] == str(checkout)
        return result

    def stopped(terminal, data):
        terminal.wait(lambda: all(not running(data[process]) for process in ('leader', 'worker')))

    def expect_stopping(terminal):
        terminal.wait(lambda: 'Stopping preview' in (screen := terminal.text())
                      and 'Preview running' not in screen and 'What to review' not in screen)

    def approve(terminal):
        terminal.expect('>[ Launch ]')
        terminal.send(b'\r')

    def paste(terminal, text):
        terminal.send(b'\x1b[200~' + text.encode() + b'\x1b[201~')

    def save_and_launch(terminal):
        terminal.send(b'\r')
        terminal.expect('>[ Save & launch ]')
        terminal.send(b'\r')

    def turn(turn_id, status, text):
        return dict(id=turn_id, status=status, items=[
            dict(id=turn_id, type='agentMessage', text=text, phase='final_answer')
        ])

    def review_pid(terminal, gate):
        waiting = home / f'review-{gate}.waiting'
        terminal.wait(waiting.exists)
        return int(waiting.read_text())

    def click(terminal, column, row):
        terminal.send(f'\x1b[<0;{column + 1};{row + 1}M\x1b[<0;{column + 1};{row + 1}m'.encode())

    def click_stop(terminal):
        for row in range(terminal.dimensions[0]):
            column = terminal.line(row).find('[ Stop preview ]')
            if column >= 0:
                click(terminal, column, row)
                return
        raise AssertionError('Stop preview button was not rendered')

    def received():
        path = home / 'terminal-input.bin'
        return path.read_bytes() if path.exists() else b''

    terminal = Terminal(args, {
        **os.environ,
        'PATH': str(home) + os.pathsep + os.environ['PATH'],
        'WAYLAND_DISPLAY': 'test-clipboard',
        'TRACR_FIXTURE_CLIPBOARD': str(clipboard),
    }, start_tab=None, keep_project_prompt=True)
    try:
        terminal.expect('Create agent project?')
        terminal.send(b'\x1b')
        terminal.wait(lambda: 'Create agent project?' not in terminal.text())
        terminal.expect_focus('Sessions')
        terminal.workspace_tab('Projects')
        terminal.expect('Task first')
        assert not (home / 'launch.json').exists()
        command_path.unlink()
        terminal.send(b'\x1b~')
        terminal.expect('Activity panel (1)')
        terminal.send(F5)
        terminal.expect('Set up preview')
        terminal.expect('Shared project')
        assert not (home / 'launch.json').exists()
        paste(terminal, '"unclosed')
        terminal.expect('Close the quote')
        terminal.send(b'\x15')
        paste(terminal, 'python3 ./preview.py setup "雪 and spaces" ""')
        terminal.resize(16, 40)
        terminal.expect('Save & launch')
        terminal.resize(24, 80)
        save_and_launch(terminal)
        setup = preview_moment(terminal, 'setup')
        assert setup['args'] == ['雪 and spaces', '']
        assert not (home / 'launch.json').exists()
        assert 'command = ["python3", "./preview.py", "setup", "雪 and spaces", ""]' in command_path.read_text()
        # The preview process writes its record before Tracr draws its modal.
        # Wait for both transitions before activating the row underneath it.
        terminal.expect('Preview running')
        terminal.send(b'\x1b')
        terminal.wait(lambda: 'Preview running' not in terminal.text())
        terminal.select_open_session('Task first')
        assert running(setup['leader'])
        terminal.send(b'\r')
        terminal.wait((home / 'launch.json').exists)
        terminal.expect('F5 Preview')
        assert '--remote' in json.loads((home / 'launch.json').read_text())['args']
        terminal.send(F5)
        terminal.expect('Preview running')
        assert running(setup['leader'])
        terminal.send(F5)
        stopped(terminal, setup)
        terminal.expect('F5 Preview')
        record.unlink()
        (checkout / 'launches').unlink()

        command_path.write_text((main / '.aiproj/launcher').read_text() + '# keep project comment\n')
        terminal.send(EDIT)
        terminal.expect('Edit preview')
        terminal.expect('python3 ./preview.py live')
        terminal.send(b'\x15')
        draft = '  python3 ./preview.py "雪 ' + 'long argument ' * 6 + '  '
        paste(terminal, draft)
        terminal.expect('Close the quote')
        terminal.send(b'\t')
        terminal.expect('>[ ⧉ Copy ]')
        terminal.send(b'\r')
        terminal.expect('Command copied.')
        assert clipboard.read_bytes() == draft.encode()
        assert command_path.read_bytes() == shared + b'# keep project comment\n'
        assert not record.exists()
        terminal.send(b'\x1b[Z\x15')
        paste(terminal, 'python3 ./preview.py local "one argument"')
        terminal.send(b'\t\t\x1b[C')
        terminal.expect('This checkout only')
        terminal.send(b'\t\t\t')
        terminal.expect('>[ Save & launch ]')
        config.write_text('# external change\ncodex_homes = []\n')
        terminal.send(b'\r')
        terminal.expect('Settings changed on disk')
        assert not record.exists()
        terminal.send(b'\x12')
        terminal.expect('Your draft is still here')
        terminal.send(b'\r')
        terminal.expect('>[ Save & launch ]')
        terminal.send(b'\x1b[Z\r')
        # The terminal hint can repaint before the old editor contents disappear.
        terminal.wait(lambda: 'F5 Preview' in terminal.text() and 'This checkout only' not in terminal.text())
        assert '# external change' in config.read_text()
        assert 'one argument' in config.read_text()
        assert '# keep project comment' in command_path.read_text()
        assert not record.exists()

        terminal.send(EDIT)
        terminal.expect('This checkout only')
        terminal.send(b'\x04')
        terminal.expect('Use shared command?')
        terminal.send(b'\t')
        terminal.expect('>[ Use shared ]')
        terminal.send(b'\r')
        terminal.expect('Checkout override removed')
        terminal.expect('python3 ./preview.py live')
        assert 'one argument' not in config.read_text()
        assert '# external change' in config.read_text()
        terminal.send(b'\x1b')
        terminal.wait(lambda: 'Checkout override removed' not in terminal.text() and 'F5 Preview' in terminal.text())

        settings(review_turns=[
            turn('working', 'inProgress', 'INCOMPLETE-REPLY'),
            turn('approval', 'completed', '## **Check approval**'),
        ])
        terminal.send(F5)
        terminal.expect('Launch checkout preview?')
        terminal.expect('Check approval')
        assert '**Check approval**' not in terminal.text()
        assert 'INCOMPLETE-REPLY' not in terminal.text()
        terminal.expect('>[ Launch ]')
        lines = [terminal.line(i) for i in range(terminal.dimensions[0])]
        def row(text):
            return next(i for i, line in enumerate(lines) if text in line)
        assert row('What to review') < row('Check approval') < row('Launch details')
        assert row('Launch details') < row('Checkout')
        heading_row = next(i for i, line in enumerate(lines) if 'Launch checkout preview?' in line)
        session_row = next(i for i, line in enumerate(lines) if 'Task first' in line and i > heading_row)
        border = lines[heading_row].index('╭')
        assert 'feature' in lines[heading_row].split('Launch checkout preview?', 1)[1]
        assert 'feature' not in lines[session_row]
        assert session_row == heading_row + 2
        assert lines[session_row].index('Task first') == border + 3
        # The isolated checkout path can wrap past the bottom of the body.
        terminal.send(b'\x1b[6~')
        terminal.expect('python3 ./preview.py live')
        terminal.send(b'\x1b[19~\t')  # F8 leaves the review open.
        terminal.expect('>[ Cancel ]')
        terminal.send(b'\x1b')
        terminal.wait(lambda: 'Launch checkout preview?' not in terminal.text())
        assert not record.exists()

        settings(review_gate='cancelled', review_turns=[])
        terminal.send(F5)
        terminal.expect('Launch checkout preview?')
        terminal.expect('Loading review notes')
        cancelled_pid = review_pid(terminal, 'cancelled')
        terminal.send(b'\x1b')
        terminal.wait(lambda: not running(cancelled_pid))
        assert not record.exists()

        settings(review_gate='first', review_turns=[
            turn('working', 'inProgress', 'INCOMPLETE-REPLY'),
            turn('done', 'completed',
                 '# CHECK REVIEW FILTER\n\n'
                 '| Component | Outcome | Verification | Follow-up |\n'
                 '| --- | --- | --- | --- |\n'
                 '| **Preview** | Passed | Verified | Ready |\n\n'
                 + 'Review line.\n' * 32 + 'REVIEW END'),
        ])
        terminal.send(F5)
        terminal.expect('Launch checkout preview?')
        terminal.expect('Loading review notes')
        review_pid(terminal, 'first')
        approve(terminal)
        first = preview_moment(terminal, 'live')

        terminal.send(F5_REPEAT + F5_RELEASE + b'\x1b[O\x1b[I')
        terminal.expect('Preview running')
        terminal.expect('Loading review notes')
        assert any(str(checkout) in terminal.line(i) or 'feature' in terminal.line(i)
                   for i in range(terminal.dimensions[0]))
        assert running(first['leader'])
        (home / 'review-first.release').touch()
        terminal.expect('What to review')
        terminal.expect('CHECK REVIEW FILTER')
        terminal.expect('Preview │ Passed')
        assert '# CHECK REVIEW FILTER' not in terminal.text()
        assert '**Preview**' not in terminal.text()
        assert 'INCOMPLETE-REPLY' not in terminal.text()
        terminal.send(b'\x1b[6~' * 8)
        terminal.expect('REVIEW END')
        terminal.resize(16, 40)
        terminal.expect('What to review')
        terminal.send(b'\x1b[5~' * 20)
        terminal.expect('Component: Preview')
        terminal.expect('>[ Stop preview ]')
        assert all(text not in terminal.text() for text in ('Session details', 'Checkout', 'window switcher'))
        terminal.resize(24, 80)

        before = received()
        terminal.send(b'blocked-keys ' + ENTER_REPEAT + ENTER_RELEASE)
        paste(terminal, 'blocked-paste')
        click(terminal, 0, 0)
        terminal.expect('Preview running')
        assert not terminal.workspace_visible()
        assert running(first['leader'])
        assert received() == before
        assert (checkout / 'launches').read_text().splitlines() == ['live']

        terminal.expect('>[ Stop preview ]')
        terminal.send(b'\r')
        expect_stopping(terminal)
        assert running(first['leader'])
        stopped(terminal, first)
        terminal.expect('F5 Preview')
        assert received() == before
        assert 'Preview complete' not in terminal.text()

        settings(review_gate='retired', review_turns=[turn('old', 'completed', 'RETIRED REPLY')])
        record.unlink()
        terminal.send(F5)
        terminal.expect('Launch checkout preview?')
        assert not record.exists()
        approve(terminal)
        retired = preview_moment(terminal, 'live')
        retired_pid = review_pid(terminal, 'retired')
        terminal.resize(16, 40)
        terminal.expect('[ Stop preview ]')
        click_stop(terminal)
        expect_stopping(terminal)
        stopped(terminal, retired)
        terminal.resize(24, 80)
        terminal.expect('F5 Preview')
        assert not running(retired_pid)
        (home / 'review-retired.release').touch()

        command_path.write_text('command = ["python3", "./preview.py", "complete"]\n')
        settings(review_gate='timeout', review_turns=[])
        terminal.send(F5)
        terminal.expect('Launch checkout preview?')
        approve(terminal)
        completed = preview_moment(terminal, 'complete')
        terminal.expect('Loading review notes')
        terminal.expect('No review notes available')
        assert 'RETIRED REPLY' not in terminal.text()
        settings()
        terminal.send(b'\x1b[O')
        (checkout / 'finish-preview').touch()
        stopped(terminal, completed)
        terminal.expect('F5 Preview')
        assert 'Preview complete' not in terminal.text()
        # The completion hint belongs to the normal terminal footer.
        terminal.send(b'\x1b[I')
        terminal.expect('Preview complete · F5 Preview')

        command_path.write_text('command = ["python3", "./preview.py", "fail"]\n')
        terminal.send(F5)
        terminal.expect('Launch checkout preview?')
        terminal.send(b'\x1b[6~')
        terminal.expect('python3 ./preview.py fail')
        approve(terminal)
        failed = preview_moment(terminal, 'fail')
        stopped(terminal, failed)
        terminal.expect('fixture stdout')
        terminal.expect('fixture stderr')
        terminal.expect('Retry')
        terminal.expect('Edit command')
        record.unlink()
        terminal.send(b'\x1b[Z')
        terminal.expect('>[ Retry ]')
        terminal.send(b'\r')
        retried = preview_moment(terminal, 'fail')
        stopped(terminal, retried)
        terminal.expect('Preview failed')
        terminal.send(b'\t')
        terminal.expect('>[ Edit command ]')
        terminal.send(b'\r')
        terminal.expect('Edit preview')
        terminal.send(b'\x15')
        paste(terminal, 'python3 ./preview.py live')
        record.unlink()
        save_and_launch(terminal)
        revised = preview_moment(terminal, 'live')
        settings('active')
        terminal.send(b'\x1b')
        terminal.wait(lambda: 'Preview running' not in terminal.text())
        terminal.expect('F5 Preview')
        terminal.send(b'continue-coding')
        terminal.wait(lambda: b'continue-coding' in received())
        assert running(revised['leader'])

        # A running preview survives a local session switch in the same Tracr.
        settings()
        terminal.send(b'\x02')
        terminal.expect_focus('Sessions')
        terminal.send(b'second')
        terminal.expect('Task second')
        terminal.send(b'\r')
        terminal.wait(lambda: 'second' in json.loads((home / 'launch.json').read_text())['args'])
        terminal.expect('F5 Preview')
        assert running(revised['leader'])
        terminal.send(F5)
        terminal.expect('Preview running')
        assert json.loads(record.read_text())['leader'] == revised['leader']
        click_stop(terminal)
        stopped(terminal, revised)
        terminal.expect('F5 Preview')
    finally:
        terminal.close()

    # A background completion can enter preview without a second review
    # for an approved command. First use still requires explicit approval.
    config.write_text('')
    command_path.write_text('command = ["python3", "./preview.py", "finished"]\n')
    settings()
    terminal = open_terminal()
    try:
        def finish_turn():
            terminal.send(b'\x02')
            terminal.expect_focus('Sessions')
            settings('active')
            terminal.expect('Running')
            settings(review_turns=[turn('latest', 'completed', '**Last completed reply**')])
            terminal.expect('✓ Finished')
            terminal.send(b'\x1b')
            terminal.expect('Esc Back to chat')
            terminal.expect('F5 Run')
            terminal.expect('Last completed reply')

        def review_reads():
            requests = (json.loads(line) for line in (home / 'requests.jsonl').read_text().splitlines())
            return sum(r['method'] == 'thread/turns/list' and r['params'].get('itemsView') == 'full'
                       for r in requests)

        for approved in (False, True):
            record.unlink(missing_ok=True)
            reads = review_reads()
            finish_turn()
            assert not record.exists()
            terminal.send(F5)
            if not approved:
                terminal.expect('Launch checkout preview?')
                terminal.expect('Launch details')
                assert not record.exists()
                approve(terminal)
            launched = preview_moment(terminal, 'finished')
            terminal.expect('Preview running')
            terminal.expect('Last completed reply')
            assert review_reads() == reads + 1
            terminal.send(F5)
            stopped(terminal, launched)
            terminal.wait(lambda: 'Stopping preview' not in terminal.text()
                          and 'Preview running' not in terminal.text())
        finish_turn()
        terminal.send(EDIT)
        terminal.expect('Edit preview')
        terminal.send(b'\x1b')
        terminal.wait(lambda: 'Edit preview' not in terminal.text())
        command_path.unlink()
        finish_turn()
        terminal.send(F5)
        terminal.expect('Set up preview')
    finally:
        terminal.close()

    config.write_text(f'# keep note\n[preview_overrides.{json.dumps(str(main))}]\ncommand = ["other"]\n')
    command_path.write_text('invalid shared TOML')
    terminal = open_terminal()
    try:
        record.unlink(missing_ok=True)
        preview_args = ['python3', './preview.py', 'override', '雪 and spaces', '--config', '']
        result = preview_cli('--config', 'config.toml', '--worktree', 'checkout/nested',
                             '--', *preview_args, cwd=home)
        assert json.loads(result.stdout) == {'worktree': str(checkout), 'command': preview_args}
        saved = config.read_text()
        assert saved.startswith('# keep note\n')
        assert tomllib.loads(saved)['preview_overrides'] == {
            str(main): {'command': ['other']},
            str(checkout): {'command': preview_args},
        }
        assert command_path.read_text() == 'invalid shared TOML'
        assert default_config.read_bytes() == previous
        terminal.send(F5)
        terminal.expect('Launch details')
        terminal.send(b'\x1b[6~')
        terminal.expect('Launch approves this command for this checkout')
        assert not record.exists()
        approve(terminal)
        overridden = preview_moment(terminal, 'override')
        assert overridden['args'] == preview_args[3:]
        git(main, 'worktree', 'remove', '--force', str(checkout))
        stopped(terminal, overridden)
        terminal.wait(lambda: 'Preview running' not in terminal.text())
    finally:
        terminal.close()

    git(main, 'worktree', 'add', '-q', str(checkout), 'feature')
    terminal = Terminal(args)
    try:
        terminal.expect_focus('Search')
        terminal.expect('Task first')
        terminal.send(F5)
        terminal.expect('Launch checkout preview?')
        approve(terminal)
        last = preview_moment(terminal, 'override')
        terminal.child.send_signal(signal.SIGTERM)
        terminal.wait(lambda: terminal.child.poll() is not None, timeout=8)
        assert terminal.child.returncode == 0
        assert all(not running(last[process]) for process in ('leader', 'worker'))
    finally:
        terminal.close()
