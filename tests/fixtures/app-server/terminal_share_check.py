"""Two Tracr windows share the same PTY, including across a window restart."""
import json
import os
from pathlib import Path
import shutil
import socket
import sys
import tempfile
import time

from pty_support import Terminal, terminal_runtime


def exited(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    return False


def picker(window):
    window.send(b'\x1b~')
    window.expect('Activity panel (')


def exit_selected(window, pid, title):
    window.select_open_session(title)
    window.send(b'\r')
    window.wait(lambda: 'Activity panel (' not in window.text() and '╭ Workspace' not in window.text())
    window.expect('COMPOSER')
    window.send(b'x')
    window.wait(lambda: exited(pid))
    window.wait(lambda: 'COMPOSER' not in window.text())
    window.send(b'\x02')
    window.expect_focus('Search')


binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-share-') as directory:
    root = Path(directory)
    project = root / 'listed'
    project.mkdir()
    fake = root / 'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)
    other_home = root / 'other'
    other_project = other_home / 'listed'
    other_project.mkdir(parents=True)
    for home, folder in ((root, project), (other_home, other_project)):
        (home / 'fake.json').write_text(json.dumps({
            'report_size': True, 'scroll_fixture': True, 'shared_update': True, 'report_new_session_id': True, 'read_cwd': str(folder),
        }))
    command = [binary, '--codex-home', directory, '--codex-bin', str(fake), str(project)]
    other_command = [binary, '--codex-home', str(other_home), '--codex-bin', str(fake), str(other_project)]
    clipboard = root / 'clipboard.txt'
    copy = root / 'wl-copy'
    copy.write_text('#!/bin/sh\ncat > "$TRACR_FIXTURE_CLIPBOARD"\n')
    copy.chmod(0o755)

    # Recover a socket left by a previous host, including in a long runtime path.
    host_dir = Path(terminal_runtime()) / 'tracr'
    host_dir.mkdir(mode=0o700)
    fd = os.open(host_dir, os.O_DIRECTORY)
    try:
        with socket.socket(socket.AF_UNIX) as stale:
            stale.bind(f'/proc/self/fd/{fd}/terminals.sock')
    finally:
        os.close(fd)

    windows = []
    try:
        # Both clients start while neither has waited for the host to come up.
        first = Terminal(command, {**os.environ, 'TRACR_FIXTURE_LAUNCH_TOKEN': 'first',
                                   'PATH': str(root) + os.pathsep + os.environ['PATH'],
                                   'WAYLAND_DISPLAY': 'test-clipboard',
                                   'TRACR_FIXTURE_CLIPBOARD': str(clipboard)},
                         start_tab='Folders')
        windows.append(first)
        second = Terminal(other_command, {**os.environ, 'TRACR_FIXTURE_LAUNCH_TOKEN': 'second'},
                          start_tab='Folders')
        windows.append(second)
        for window in windows:
            window.wait(window.drawer_focused)
            window.workspace_tab('Search')
        first.inspect('ID: first')
        first.create_session()
        first.expect('COMPOSER')

        def launch():
            return json.loads((root / 'launch.json').read_text())

        new_pid = launch()['pid']
        assert launch()['args'][0] == '--cd'
        assert launch()['launch_token'] == 'first'

        second.inspect('ID: first')
        second.send(b'\r')
        other_launch = other_home / 'launch.json'
        second.wait(other_launch.exists)
        independent = json.loads(other_launch.read_text())
        independent_pid = independent['pid']
        assert independent['launch_token'] == 'second'
        assert independent['cwd'] == str(other_project)
        second.expect('COMPOSER')

        second.send(b'\x02')
        picker(second)
        second.expect('Untitled · listed')
        second.expect('Open · Task')
        second.expect('other/listed')
        second.resize(80, 145)
        second.select_open_session('Untitled · listed')
        second.send(b'\r')
        second.expect('HISTORY-0199')
        first.expect('Read-only')

        def size():
            return json.loads((root / f'terminal-size-{new_pid}.json').read_text())

        second.wait(lambda: size()['columns'] == 145 and size()['rows'] == 79)
        assert not exited(new_pid)
        assert len(list(root.rglob('launch-*.json'))) == 2

        first.resize(40, 180)
        second.send(b'b')
        second.expect('SHARED-UPDATE-1')
        marker = 'SHARED-UPDATE-1'
        first.expect(marker)
        row = next(row for row in range(first.dimensions[0]) if marker in first.line(row))
        start = first.line(row).index(marker) + 1
        end = start + len(marker) - 1
        first.send(f'\x1b[<0;{start};{row+1}M\x1b[<32;{end};{row+1}M'
                   f'\x1b[<0;{end};{row+1}m\x1bc'.encode())
        first.wait(lambda: clipboard.exists() and clipboard.read_text() == marker)
        first.send(b'\x1b[<64;20;10M' * 3)
        first.expect('↑ 9 lines')
        first.wait(lambda: 'SHARED-UPDATE-1' not in first.text())
        top = first.line(1)
        assert 'HISTORY-' in top
        second.send(b'b')
        second.expect('SHARED-UPDATE-2')
        first.expect('↑ 10 lines')
        assert first.line(1) == top
        assert 'SHARED-UPDATE-2' not in first.text()
        first.send(b'\x1b[<64;20;10M' * 25)
        first.expect('HISTORY-0100')
        assert 'HISTORY-0100' not in second.text()
        first.send(b'\x1b[<65;20;10M' * 50)
        first.expect('SHARED-UPDATE-2')
        first.expect('Read-only · Enter to take control')
        first.send(b'u\x1b[13;2u\x1b[13;1:2u\x1b[13;1:3u')
        second.send(b'r')
        inputs = root / 'terminal-input.bin'
        second.wait(lambda: inputs.exists() and inputs.read_bytes().endswith(b'r'))
        assert b'u' not in inputs.read_bytes()
        assert (size()['rows'], size()['columns']) == (79, 145)

        # Report all key events so even a leaked Enter release would reach the child.
        second.send(b'e')
        first.expect('KEY-EVENTS')
        before = inputs.read_bytes()
        assert before.endswith(b're')
        first.resize(80, 180)
        first.send(b'\r')
        second.expect('Read-only')
        first.wait(lambda: 'Read-only' not in first.text())
        first.wait(lambda: size()['columns'] == 180 and size()['rows'] == 79)
        assert inputs.read_bytes() == before
        first.send(b'\x1b[13;1:2u\x1b[13;1:3u\r')
        first.expect('KEY-EVENTS-DONE')
        assert inputs.read_bytes() == before + b'\x1b[13;1u'
        first.send(b's')
        first.wait(lambda: inputs.read_bytes().endswith(b'us'))

        for window in windows:
            window.send(b'\x02q')
            window.wait(lambda: window.child.poll() is not None)
            assert window.child.returncode == 0
        assert not exited(new_pid) and not exited(independent_pid)

        reopened = Terminal(command)
        # Folders at the common parent shows sessions from both profiles.
        observer = Terminal([*command[:-1], str(root)], start_tab='Folders')
        windows.extend([reopened, observer])
        picker(reopened)
        reopened.expect('Activity panel (2)')
        reopened.expect('Open · Untitled · listed')
        reopened.select_open_session('Untitled · listed')
        reopened.send(b'\r')
        reopened.expect('HISTORY-0199')
        reopened.send(b't')
        reopened.wait(lambda: inputs.read_bytes().endswith(b'ust'))

        observer.expect_focus('Folders')
        observer.expect('Open · Untitled · listed')
        observer.action('Zoom into selected folder')
        observer.expect_focus('Folders · ' + str(root))
        observer.send(b'\x1b[H')
        def folder_selection():
            observer.text()
            rows, cols = observer.dimensions
            lines = (''.join(observer.cells.get((y, x), ' ') for x in range(cols)) for y in range(rows))
            return next((line for line in lines if line.partition('┃')[2].startswith('>')), '')
        observer.wait(lambda: 'tracr-share-' in folder_selection())
        for _ in range(3):
            selected = folder_selection()
            if 'Open · Untitled · listed' in selected:
                break
            observer.send(b'\x1b[B')
            observer.wait(lambda: folder_selection() != selected)
        assert 'Open · Untitled · listed' in folder_selection()
        observer.send(b'\r')
        observer.expect('HISTORY-0199')
        reopened.expect('Read-only')
        observer.send(b'b')
        observer.wait(lambda: inputs.read_bytes().endswith(b'ustb'))
        assert len(list(root.rglob('launch-*.json'))) == 2

        observer.send(b'\x1b`')
        observer.expect_focus('Folders')
        observer.expect('Open · Untitled · listed')
        picker(observer)
        exit_selected(observer, new_pid, 'Untitled · listed')
        observer.wait(lambda: 'Open · Untitled · listed' not in observer.text())
        reopened.wait(lambda: 'HISTORY-0199' not in reopened.text())
        picker(reopened)
        reopened.expect('Activity panel (1)')
        exit_selected(reopened, independent_pid, 'Open · Task')
        picker(reopened)
        reopened.expect('No open sessions')
        reopened.send(b'\x1b~')
        reopened.wait(lambda: 'Activity panel (' not in reopened.text())
        reopened.finish()
        observer.finish()

        # Titles follow the conversation in each terminal, even when both
        # terminals share a folder and another window uses a different home.
        config = root / 'fake.json'
        settings = json.loads(config.read_text())
        settings.update(session_title_fixture=True, session_titles={}, report_new_session_id=False)

        def save_titles():
            pending = config.with_suffix('.tmp')
            pending.write_text(json.dumps(settings))
            pending.replace(config)

        def thread_id(index):
            return f'{index:08d}-0000-4000-8000-abcdef000000'

        save_titles()
        (root / 'created.json').unlink(missing_ok=True)
        owner = Terminal(command)
        witness = Terminal([*other_command[:-1], str(root)], start_tab='Folders')
        windows.extend([owner, witness])
        owner.inspect('ID: first')
        owner.create_session()
        owner.wait(lambda: '╭ Workspace' not in owner.text())
        owner.expect('COMPOSER')
        first_title_pid = launch()['pid']
        owner.send(b'?1')
        owner.send(b'\x02')
        owner.expect('Untitled · listed')
        requests = root / 'requests.jsonl'
        owner.wait(lambda: thread_id(1) in requests.read_text())
        settings['session_titles'][thread_id(1)] = {'preview': 'Explain the parser'}
        save_titles()
        owner.expect('Explain the parser')
        witness.expect('Open · Explain the parser')

        owner.create_session()
        owner.wait(lambda: launch()['pid'] != first_title_pid and '╭ Workspace' not in owner.text())
        owner.expect('COMPOSER')
        settings['session_titles'][thread_id(1)]['name'] = 'Parser notes'
        settings['session_titles'][thread_id(2)] = {
            'preview': 'Update the docs', 'name': 'Documentation\x1b',
        }
        save_titles()
        owner.send(b'2\x02')
        owner.expect('Parser notes')
        owner.expect(r'Documentation\u{1b}')
        witness.expect('Open · Parser notes')
        witness.expect(r'Open · Documentation\u{1b}')
        picker(owner)
        owner.expect('Activity panel (2)')
        owner.expect('Open · Parser notes')
        owner.expect(r'Open · Documentation\u{1b}')

        # Switch the second terminal away while a reply for its old thread is
        # pending. The stale reply must never become the new thread's title.
        second_title = settings['session_titles'][thread_id(2)]
        second_title.update(name='Stale documentation', delay=1.5)
        save_titles()
        offset = requests.stat().st_size
        owner.wait(lambda: thread_id(2) in requests.read_text()[offset:])
        owner.select_open_session(r'Documentation\u{1b}')
        owner.send(b'\r')
        owner.wait(lambda: 'Activity panel (' not in owner.text() and '╭ Workspace' not in owner.text())
        owner.expect('COMPOSER')
        owner.send(b'3\x02')
        owner.expect('Untitled · listed')
        settings['session_titles'][thread_id(3)] = {'preview': 'Check the release'}
        save_titles()
        owner.expect('Check the release')
        witness.expect('Open · Check the release')
        assert 'Stale documentation' not in owner.text()
        assert 'Stale documentation' not in witness.text()

        picker(owner)
        for title in ('Parser notes', 'Check the release'):
            owner.expect(f'Open · {title}')
        title_pids = [record['pid'] for path in root.glob('launch-*.json')
                      if (record := json.loads(path.read_text()))['cwd'] == str(project)
                      and not exited(record['pid'])]
        assert len(title_pids) == 2
        # Both switched sessions can be opened and exited by title.
        for title, pid in zip(('Parser notes', 'Check the release'), sorted(title_pids)):
            exit_selected(owner, pid, title)
            picker(owner)
        owner.expect('No open sessions')
        owner.send(b'\x1b~')
        owner.wait(lambda: 'Activity panel (' not in owner.text())
        owner.finish()
        witness.finish()

        # Both windows see an empty folder and press Enter before either can
        # depend on the next shared-terminal inventory poll.
        settings['report_new_session_id'] = True
        save_titles()
        empty = root / 'empty'
        empty.mkdir()
        race_command = [*command[:-1], str(empty)]
        race = [Terminal(race_command, start_tab='Folders') for _ in range(2)]
        windows.extend(race)
        for window in race:
            window.expect_focus('Folders')
            window.workspace_tab('Search')
            window.expect('No matching sessions')
            window.workspace_tab('Folders')
        for window in race:
            window.send(b'\r')
        for window in race:
            window.expect('COMPOSER')
        launches = [json.loads(path.read_text()) for path in root.glob('launch-*.json')]
        created = [launch for launch in launches if launch['cwd'] == str(empty)]
        assert len(created) == 1, created
        race[1].send(b'\x02')
        picker(race[1])
        race[1].expect('Activity panel (1)')
        exit_selected(race[1], created[0]['pid'], 'Untitled · empty')
        picker(race[1])
        race[1].expect('No open sessions')
        race[1].send(b'\x1b~')
        race[1].wait(lambda: 'Activity panel (' not in race[1].text())
        race[0].wait(lambda: 'COMPOSER' not in race[0].text())
        for window in race:
            window.finish()

        # The host removes its socket once both the terminals and clients are gone.
        deadline = time.monotonic() + 5
        while (host_dir / 'terminals.sock').exists() and time.monotonic() < deadline:
            time.sleep(.05)
        assert not (host_dir / 'terminals.sock').exists()
        print('shared terminals: passed')
    finally:
        for window in windows:
            window.close()
