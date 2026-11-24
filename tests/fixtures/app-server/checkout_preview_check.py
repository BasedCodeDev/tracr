"""Run a managed checkout preview through the interactive terminal."""
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import tomllib

from pty_support import Terminal, fixture_daemon

F5 = b'\x1b[15~'
ALT_BACKTICK = b'\x1b`'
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
with (
    tempfile.TemporaryDirectory(prefix='tracr-checkout-preview-') as directory,
    tempfile.TemporaryDirectory(prefix='pv-') as daemon_directory,
    socket.socket(socket.AF_UNIX) as daemon,
):
    home = Path(directory)
    # Linked-worktree launches require a reachable control socket. The fake
    # Codex executable continues to provide the terminal and app-server replies.
    daemon_socket = Path(daemon_directory) / 's'
    daemon.bind(str(daemon_socket))
    daemon.listen(128)
    control = home / 'app-server-control'
    control.mkdir()
    (control / 'app-server-control.sock').symlink_to(daemon_socket)

    main = home / 'main'
    main.mkdir()
    git(main, 'init', '-q')
    (main / 'nested').mkdir()
    (main / 'nested' / 'file').touch()
    (main / '.tracr-preview.toml').write_text('command = ["python3", "./preview.py", "live"]\n')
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
    command_path = checkout / '.tracr-preview.toml'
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

    def exit_attention(terminal, key=ALT_BACKTICK):
        terminal.expect('Exit Attention mode')
        terminal.send(key)
        terminal.wait(lambda: 'Exit Attention mode' not in terminal.text())

    def launch_from_editor(terminal):
        terminal.send(EDIT)
        terminal.expect('Edit preview')
        save_and_launch(terminal)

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
    }, start_in_sessions=False)
    try:
        terminal.expect_focus('Folders')
        terminal.expect('Task first')
        assert not (home / 'launch.json').exists()
        command_path.unlink()
        terminal.send(F5)
        terminal.expect('Set up preview')
        terminal.expect('Shared project')
        terminal.expect('Exit Attention mode')
        terminal.expect('COMPOSER first')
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
        assert '--remote' in json.loads((home / 'launch.json').read_text())['args']
        assert 'command = ["python3", "./preview.py", "setup", "雪 and spaces", ""]' in command_path.read_text()
        exit_attention(terminal, EDIT)
        stopped(terminal, setup)
        terminal.expect('F5 Preview')
        record.unlink()
        (checkout / 'launches').unlink()

        command_path.write_text((main / '.tracr-preview.toml').read_text() + '# keep project comment\n')
        terminal.send(EDIT)
        terminal.expect('Edit preview')
        terminal.expect('python3 ./preview.py live')
        terminal.send(b'\x15')
        draft = '  python3 ./preview.py "雪 ' + 'long argument ' * 6 + '  '
        paste(terminal, draft)
        terminal.expect('Close the quote')
        terminal.send(b'\t')
        terminal.expect('>[ Copy ]')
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
        terminal.expect('python3 ./preview.py live')
        terminal.expect('>[ Launch ]')
        lines = [terminal.line(i) for i in range(terminal.dimensions[0])]
        def row(text):
            return next(i for i, line in enumerate(lines) if text in line)
        assert row('What to review') < row('Check approval') < row('Launch details')
        assert row('Launch details') < row('Checkout') < row('python3 ./preview.py live')
        heading_row = next(i for i, line in enumerate(lines) if 'Launch checkout preview?' in line)
        session_row = next(i for i, line in enumerate(lines) if 'Task first' in line and i > heading_row)
        border = lines[heading_row].index('╭')
        assert 'feature' in lines[heading_row].split('Launch checkout preview?', 1)[1]
        assert 'feature' not in lines[session_row]
        assert session_row == heading_row + 2
        assert lines[session_row].index('Task first') == border + 3
        terminal.send(b'\x1b[19~\t')  # F8 leaves the review open.
        terminal.expect('>[ Cancel ]')
        exit_attention(terminal)
        terminal.wait(lambda: 'Launch checkout preview?' not in terminal.text())
        assert not record.exists()

        settings(review_gate='cancelled', review_turns=[])
        terminal.send(F5)
        terminal.expect('Launch checkout preview?')
        terminal.expect('Loading review notes')
        cancelled_pid = review_pid(terminal, 'cancelled')
        exit_attention(terminal)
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
        assert any('feature' in terminal.line(i).partition('Task first')[2] for i in range(terminal.dimensions[0]))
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
        assert 'feature' not in terminal.line(0)
        assert all(text not in terminal.text() for text in ('Session details', 'Checkout', 'window switcher'))
        terminal.resize(24, 80)

        before = received()
        terminal.send(b'blocked-keys ' + ENTER_REPEAT + ENTER_RELEASE)
        paste(terminal, 'blocked-paste')
        click(terminal, 0, 0)
        terminal.expect('Preview running')
        assert not terminal.drawer_focused()
        assert running(first['leader'])
        assert received() == before
        assert (checkout / 'launches').read_text().splitlines() == ['live']

        terminal.expect('>[ Stop preview ]')
        terminal.send(b'\r')
        expect_stopping(terminal)
        assert running(first['leader'])
        terminal.send(b'during-cleanup' + ENTER_REPEAT + ENTER_RELEASE)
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
        exit_attention(terminal)
        terminal.send(b'\x1b[I')
        terminal.expect('Preview complete · F5 Preview')

        command_path.write_text('command = ["python3", "./preview.py", "fail"]\n')
        terminal.send(F5)
        terminal.expect('Launch checkout preview?')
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
        stopped(terminal, revised)
        terminal.expect('F5 Preview')

        settings()
        record.unlink()
        exit_attention(terminal)
        launch_from_editor(terminal)
        backgrounded = preview_moment(terminal, 'live')
        terminal.send(b'\x1b`')
        terminal.expect_focus('Folders · ')
        terminal.send(b'\x02')
        stopped(terminal, backgrounded)

        # Open another terminal and use the drawer's picker to switch to it
        # directly from the reviewing terminal.
        terminal.send(b'\x1b`/second\r')
        terminal.expect('> Task second')
        terminal.send(b'\r')
        terminal.wait(lambda: 'second' in json.loads((home / 'launch.json').read_text())['args'])
        terminal.expect('F5 Preview')
        terminal.send(b'\x02/first\r')
        terminal.expect('> Task first')
        terminal.send(b'\r')
        terminal.expect('F5 Preview')
        record.unlink()
        launch_from_editor(terminal)
        switched = preview_moment(terminal, 'live')
        terminal.expect('Preview running')
        terminal.send(b'\x1b`g')
        terminal.expect('Open sessions (2)')
        assert running(switched['leader'])
        terminal.send(b'\x1b[F\r')
        stopped(terminal, switched)
        terminal.expect('F5 Preview')

        # Both terminals need attention. Check their live status in the picker
        # and identify the attached terminal by its visible composer.
        approval = dict(type='active', activeFlags=['waitingOnApproval'])
        user_input = dict(type='active', activeFlags=['waitingOnUserInput'])
        titles = {session: {'name': f'Task {session}'} for session in ('first', 'second')}
        settings(live_threads=dict(first=approval, second=user_input), live_metadata=titles)
        terminal.resize(30, 120)

        def expect_attached(session, waiting):
            terminal.send(b'\x1b`o')
            terminal.expect('Open sessions (2)')
            terminal.expect('Approval · Task first')
            if waiting == 2:
                terminal.expect('Input · Task second')
            terminal.expect(f'COMPOSER {session}')

        def close_picker():
            terminal.send(b'\x1b')
            terminal.wait(lambda: 'Open sessions (2)' not in terminal.text())

        expect_attached('second', 2)
        inputs = received()
        terminal.send(b'\x1b~')
        close_picker()
        terminal.action('Next attention')
        terminal.wait(lambda: 'Actions & shortcuts' not in terminal.text() and not terminal.drawer_focused())
        terminal.expect('F5 Preview')
        expect_attached('first', 2)
        close_picker()
        terminal.send(b'\x1b`')
        terminal.expect('F5 Preview')
        # Shifted backtick in CSI-u with a press, repeat, and release.
        terminal.send(b'\x1b[96;4u\x1b[96;4:2u\x1b[96;4:3u')
        expect_attached('second', 2)
        close_picker()
        terminal.send(b'\x1b~')
        terminal.expect('F5 Preview')
        expect_attached('first', 2)
        close_picker()

        # An idle terminal is eligible once its latest completed turn is verified.
        idle = dict(type='idle', activeFlags=[])
        completed = turn('already-completed', 'completed', 'Check the ready checkout.')
        idle_preview = dict(live_threads=dict(first=approval, second=idle),
                            live_metadata=titles, attention_turns=dict(second=[completed]))
        settings(**idle_preview, attention_gate='initial')
        terminal.wait((home / 'attention-initial.waiting').exists)
        terminal.send(b'o')
        terminal.expect('Open sessions (2)')
        terminal.expect('Idle · Task second')
        close_picker()
        terminal.send(b'\x1b`\x1b~')
        terminal.expect('Checking for completed work')
        record.unlink(missing_ok=True)
        command_path.write_text('command = ["python3", "./preview.py", "live", "ready"]\n')
        (home / 'attention-initial.release').touch()
        terminal.wait(lambda: 'Checking for completed work' not in terminal.text(), timeout=4)
        terminal.send(b'\x1b~')
        expect_attached('second', 1)
        assert 'Launch checkout preview?' not in terminal.text()
        assert not record.exists()
        close_picker()
        terminal.send(b'\x1b`' + F5)
        terminal.expect('Launch checkout preview?')
        approve(terminal)
        manual = preview_moment(terminal, 'live')
        assert manual['args'] == ['ready']
        terminal.expect('Preview running')
        terminal.send(F5)
        stopped(terminal, manual)
        terminal.expect('F5 Preview')
        exit_attention(terminal)

        # With both destinations available, a waiting session takes precedence.
        terminal.send(b'\x02')
        terminal.expect('Sessions')
        terminal.action('Next attention')
        terminal.wait(lambda: 'Actions & shortcuts' not in terminal.text() and not terminal.drawer_focused())
        expect_attached('first', 1)
        close_picker()
        assert received() == inputs, received()[len(inputs):]

        # The completed turn stays eligible and the now-approved preview launches.
        record.unlink()
        terminal.send(b'\x1b~')
        auto = preview_moment(terminal, 'live')
        terminal.expect('Check the ready checkout.')
        assert auto['args'] == ['ready']
        terminal.send(F5)
        stopped(terminal, auto)
        terminal.expect('F5 Preview')

        # Revisions followed by an interruption leave the session out of review.
        active = dict(type='active', activeFlags=[])
        settings(live_threads=dict(first=approval, second=active), live_metadata=titles)
        expect_attached('second', 1)
        terminal.expect('Running · Task second')
        close_picker()
        terminal.send(b'\x1b~')
        expect_attached('first', 1)
        close_picker()
        interrupted = turn('revision', 'interrupted', 'Stopped')
        settings(**{**idle_preview, 'attention_turns': dict(second=[interrupted, completed])})
        terminal.send(b'o')
        terminal.expect('Open sessions (2)')
        terminal.expect('Idle · Task second')
        close_picker()
        terminal.send(b'\x1b`')
        terminal.expect('F5 Preview')
        terminal.send(b'\x1b~')
        # If a request is still in flight, give it time to finish before retrying.
        terminal.wait(lambda: 'Checking for completed work' in terminal.text()
                      or 'No other sessions waiting or ready for review' in terminal.text())
        if 'Checking for completed work' in terminal.text():
            terminal.wait(lambda: 'Checking for completed work' not in terminal.text(), timeout=4)
            terminal.send(b'\x1b~')
        terminal.expect('No other sessions waiting or ready for review')
        expect_attached('first', 1)
        close_picker()
        settings()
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
        terminal.expect('Waiting for input or a result to review')
        exit_attention(terminal)
    finally:
        terminal.close()

    git(main, 'worktree', 'add', '-q', str(checkout), 'feature')
    terminal = Terminal(args)
    try:
        terminal.expect_focus('Sessions')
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
