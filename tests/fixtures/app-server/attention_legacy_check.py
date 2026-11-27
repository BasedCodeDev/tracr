"""Route between older, unidentified Codex terminals in separate worktrees."""
import json
import os
from pathlib import Path
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time

from pty_support import Terminal, fixture_daemon, terminal_runtime

F5 = b'\x1b[15~'
NEXT = b'\x1b~'
DRAWER = b'\x1b`'
OPEN_SESSIONS = b'\x1bg'


def git(cwd, *args):
    subprocess.run(['git', '-C', str(cwd), *args], check=True, capture_output=True)


def launch_legacy(fake, home, folder, title):
    # Launch exactly what a v2 host without session-ID capture would publish.
    fd = os.open(Path(terminal_runtime()) / 'tracr', os.O_DIRECTORY)
    try:
        with socket.socket(socket.AF_UNIX) as peer, peer.makefile('rb') as replies:
            peer.settimeout(2)
            peer.connect(f'/proc/self/fd/{fd}/terminals.sock')

            def request(value):
                body = json.dumps(value).encode()
                peer.sendall(struct.pack('>I', len(body)) + body)
                size, = struct.unpack('>I', replies.read(4))
                return json.loads(replies.read(size))

            assert request({'Hello': 2}) == 'Ok'
            encode = lambda value: list(os.fsencode(value))
            command = dict(executable=encode(fake), cwd=encode(folder),
                           args=[encode('--cd'), encode(folder)],
                           env=[(encode('CODEX_HOME'), encode(home)),
                                (encode('PATH'), encode(os.defpath))])
            terminal = request({'Launch': dict(command=command, key=None, title=title,
                                                size=[30, 120], preview=False, only_if_empty=False)})['Launched']
            assert terminal['key'] is None and not terminal['tracks_title']
    finally:
        os.close(fd)


def completed(id, note):
    return dict(id=id, status='completed',
                items=[dict(type='agentMessage', phase='final_answer', text=note)])


binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-attention-legacy-') as directory:
    home = Path(directory)
    main = home / 'main'
    main.mkdir()
    git(main, 'init', '-q')
    (main / '.tracr-preview.toml').write_text('command = ["sleep", "60"]\n')
    git(main, 'add', '.')
    git(main, '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', 'commit', '-qm', 'Preview')
    folders = {id: home / id for id in ('first', 'second')}
    for id, path in folders.items():
        git(main, 'worktree', 'add', '-qb', id, str(path))
    fake = home / 'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)
    config = home / 'config.toml'
    config.write_text('')
    idle = dict(type='idle')
    working = dict(type='active', activeFlags=[])
    waiting = dict(type='active', activeFlags=['waitingOnApproval'])
    turns = {'first': [completed('old-first', 'Review the first checkout.')]}

    def settings(first=idle, second=idle, **extra):
        pending = home / 'fake.next.json'
        pending.write_text(json.dumps(dict(
            db_folders={id: str(path) for id, path in folders.items()},
            live_threads=dict(first=first, second=second),
            live_metadata={id: dict(cwd=str(path), name=f'Legacy {id}') for id, path in folders.items()},
            attention_turns=turns,
            attention_hosted_fixture=True,
            **extra,
        )))
        pending.replace(home / 'fake.json')

    settings()
    t = Terminal([binary, '--config', str(config), '--codex-home', str(home),
                  '--codex-bin', str(fake), str(main)])
    try:
        launch_legacy(fake, home, folders['first'], 'Untitled · first')
        launch_legacy(fake, home, folders['second'], f'New session · {folders["second"]}')
        t.send(b'o')
        t.expect('Open sessions (2)')
        t.expect('Legacy first')
        t.expect('Legacy second')
        t.send(b'\x1b')
        t.wait(lambda: 'Open sessions (2)' not in t.text())
        # Wait for the first bounded history lookup to return before routing.
        def checked_first():
            path = home / 'requests.jsonl'
            return path.exists() and any(
                'notLoaded' in row and '"threadId": "first"' in row
                for row in path.read_text().splitlines()
            )
        t.wait(checked_first)
        t.send(NEXT)
        t.wait(lambda: 'FAKE CODING SESSION' in t.text() or 'Checking for completed work' in t.text())
        if 'Checking for completed work' in t.text():
            t.wait(lambda: 'Checking for completed work' not in t.text(), timeout=4)
            t.send(NEXT)
        t.expect('F5 Preview')
        t.send(F5)
        t.expect('Launch checkout preview?')
        t.send(b'\r')
        t.expect('Review the first checkout.')
        t.send(F5)
        t.wait(lambda: 'Preview running' not in t.text() and 'Stopping preview' not in t.text())
        t.expect('Exit Attention mode')
        t.send(DRAWER)
        t.wait(lambda: 'Exit Attention mode' not in t.text())

        settings(second=working)
        t.send(DRAWER + b'o')
        t.expect('Open sessions (2)')
        t.expect('Running · Legacy second')
        t.expect('Legacy first')
        t.send(b'\x1b')
        t.wait(lambda: 'Open sessions (2)' not in t.text())
        turns['second'] = [completed('new-second', 'Review the second checkout.')]
        settings(attention_gate='legacy')
        t.wait((home / 'attention-legacy.waiting').exists)
        t.send(NEXT)
        t.expect('Checking for completed work')
        (home / 'attention-legacy.release').touch()
        t.wait(lambda: 'Checking for completed work' not in t.text(), timeout=4)
        t.send(NEXT)
        t.expect('Preview running')
        t.expect('Legacy second')
        t.expect('Review the second checkout.')
        t.expect('FAKE CODING SESSION')
        assert 'Launch checkout preview?' not in t.text()

        def stop_preview(focused):
            t.send(F5)
            t.wait(lambda: 'Preview running' not in t.text())
            t.expect('Done & next' if focused else 'F5 Preview')

        def settings_seen():
            # Live snapshots poll every two seconds.
            deadline = time.monotonic() + 2.4
            t.wait(lambda: time.monotonic() >= deadline)

        def expect_review(id, notes):
            t.expect('Launch checkout preview?')
            t.expect(f'Legacy {id}')
            t.expect('What to review')
            t.expect(notes)
            t.expect('FAKE CODING SESSION')
            assert 'Preview running' not in t.text()

        stop_preview(False)
        settings(first=waiting)
        settings_seen()
        # F5 starts with this session even when another needs approval.
        t.send(F5)
        expect_review('second', 'Review the second checkout.')
        t.expect('Exit Attention mode')
        t.send(b'\r')
        t.expect('Preview running')
        stop_preview(True)
        t.expect('Request a revision Legacy second')

        # A new decision cannot interrupt a revision.
        settings(first=waiting)
        settings_seen()
        assert 'Request a revision Legacy second' in t.text()
        for tail in (b'draft', b'\x1b[13;1:2u', b'\x1b[O\x1b[I'):
            t.send(b'\r' + tail)
            time.sleep(.2)
            settings(first=waiting, second=working)
            settings_seen()
            assert 'Request a revision Legacy second' in t.text()
            settings(first=waiting)
            settings_seen()

        t.send(b'\r')
        t.expect('Could not confirm Codex started')
        settings(first=waiting, second=working)
        settings_seen()
        assert 'Request a revision Legacy second' in t.text()
        settings(first=waiting)
        settings_seen()

        t.send(b'revise\r')
        time.sleep(.2)
        settings(first=waiting, second=working)
        t.expect('Approval needed Legacy first')
        # The heading may arrive before the previous waiting panel is erased.
        t.wait(lambda: 'Waiting for input or a result to review' not in t.text())
        t.send(b'\r')
        time.sleep(.2)
        settings(first=working, second=working)
        t.expect('Waiting for input or a result to review')

        # A completed turn wakes the queue and opens a review immediately.
        turns['first'] = [completed('ready-to-review', 'Check the revised result.')]
        settings(second=working)
        expect_review('first', 'Check the revised result.')
        t.send(b'\r')
        t.expect('Preview running')
        stop_preview(True)

        t.send(b'\x1b[18~')  # Done reviewing the first session.

        second_config = folders['second'] / '.tracr-preview.toml'
        second_config.unlink()
        turns['second'] = [completed('ready-for-test', 'Check the second revision.')]
        settings(first=working)
        t.expect('Set up preview')
        t.expect('FAKE CODING SESSION')
        t.send(b'\x1b')
        t.expect('Request a revision Legacy second')
        second_config.write_text('command = ["false"]\n')
        t.send(F5)
        expect_review('second', 'Check the second revision.')
        t.send(b'\r')
        t.expect('Preview failed')
        t.send(b'\x1b')
        t.wait(lambda: 'Preview failed' not in t.text() and 'Done & next' in t.text())
        t.send(b'\x1b[18~')  # F7 Done & next
        t.expect('Waiting for input or a result to review')
        settings_seen()
        assert 'Waiting for input or a result to review' in t.text()

        settings(first=working, second=working)
        settings_seen()
        turns['second'] = [completed('new-result', 'A new result after review.')]
        second_config.write_text('command = ["sleep", "60"]\n')
        settings(first=working)
        expect_review('second', 'A new result after review.')
        t.send(b'\r')
        t.expect('Preview running')
        t.send(b'\x1b[O')  # Focus leaves Tracr for the preview.
        t.send(b'\x1b[I')  # Focus returns before stopping and revising.
        stop_preview(True)

        # Only the terminal reports this short turn. The daemon still says
        # the source is idle. Passive pointer motion must preserve the handoff.
        settings(first=waiting, attention_hosted_turn='second')
        settings_seen()
        t.send(b'revise\r\x1b[<35;30;4M')
        t.expect('Approval needed Legacy first')
        # The heading may arrive before the previous waiting panel is erased.
        t.wait(lambda: 'Waiting for input or a result to review' not in t.text())
        t.send(b'\r')
        time.sleep(.2)
        settings(first=working)
        t.expect('Waiting for input or a result to review')
        settings_seen()
        assert 'Waiting for input or a result to review' in t.text()
        t.send(DRAWER)  # Exit Attention mode
        t.wait(lambda: 'Exit Attention mode' not in t.text())
        t.send(DRAWER + b'O')
        t.expect('Open sessions (2)')
        t.select_open_session('Legacy second')
        t.send(F5)
        expect_review('second', 'A new result after review.')

        t.send(OPEN_SESSIONS + b'\r')
        t.expect('Preview running')
        assert 'Open sessions (2)' not in t.text()
        stop_preview(True)
        t.expect('Request a revision Legacy second')

        t.send(OPEN_SESSIONS)
        t.expect('Open sessions (2)')
        t.send(OPEN_SESSIONS)
        t.wait(lambda: 'Open sessions (2)' not in t.text())
        t.expect('Request a revision Legacy second')

        t.send(OPEN_SESSIONS)
        t.expect('Open sessions (2)')
        t.send(b'\r')
        t.wait(lambda: 'Open sessions (2)' not in t.text())
        t.expect('Request a revision Legacy second')

        t.send(OPEN_SESSIONS)
        t.expect('Open sessions (2)')
        t.select_open_session('Legacy first')
        fixture_daemon(home)
        t.send(b'\r')
        t.wait(lambda: 'Exit Attention mode' not in t.text() and 'Open sessions (2)' not in t.text())
        t.expect('first [Drawer]')
        t.expect('FAKE CODING SESSION')
        print('legacy routing and the focused review, approval, and revision loop: passed')
    finally:
        t.close()
