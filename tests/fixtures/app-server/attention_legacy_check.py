"""Review an unidentified legacy terminal locally and skip it in shared attention."""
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


def git(cwd, *args):
    subprocess.run(['git', '-C', str(cwd), *args], check=True, capture_output=True)


def launch_legacy(fake, home, folder, title):
    # Simulate a terminal launched before session-ID capture.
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

            assert request({'Hello': 5}) == 'Ok'
            encode = lambda value: list(os.fsencode(value))
            command = dict(executable=encode(fake), cwd=encode(folder),
                           args=[encode('--cd'), encode(folder)],
                           env=[(encode('CODEX_HOME'), encode(home)),
                                (encode('PATH'), encode(os.defpath))])
            terminal = request({'Launch': dict(command=command, key=None, title=title,
                                                size=[30, 120], preview=False, only_if_empty=False,
                                                observe_existing=False)})['Launched']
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
    (main / '.aiproj').mkdir()
    (main / '.aiproj/launcher').write_text('command = ["sleep", "60"]\n')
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
    fixture_daemon(home)
    t = Terminal([binary, '--config', str(config), '--codex-home', str(home),
                  '--codex-bin', str(fake), str(folders['first'])])
    try:
        launch_legacy(fake, home, folders['first'], 'Untitled · first')
        launch_legacy(fake, home, folders['second'], f'New session · {folders["second"]}')
        t.send(b'o')
        t.expect('Open sessions (2)')
        t.expect('Legacy first')
        t.expect('Legacy second')
        t.send(NEXT)
        t.expect('No reachable sessions need attention')
        assert 'Open sessions (2)' in t.text()
        assert 'FAKE CODING SESSION' not in t.text()

        t.send(b'\x1b')
        t.wait(lambda: 'Open sessions (2)' not in t.text())
        # The Sessions panel lists the unidentified terminal separately from saved history.
        t.expect('Legacy first')
        t.send(b'\x1b[H\x1b[B\r')
        t.expect('F5 Preview')
        t.send(F5)
        t.expect('Launch checkout preview?')
        t.send(b'\r')
        t.expect('Preview running')
        t.send(NEXT)
        t.expect('No reachable sessions need attention')
        assert 'Preview running' in t.text()
        t.send(F5)
        t.wait(lambda: 'Preview running' not in t.text() and 'Stopping preview' not in t.text())
        t.expect('Request a revision')

        # New readiness in the detached session and a reply leave the current review visible.
        settings(first=working, second=waiting)
        t.send(b'revise\r')
        deadline = time.monotonic() + 2.4
        t.wait(lambda: time.monotonic() >= deadline)
        t.expect('Request a revision')

        t.send(b'\x1b[18~')
        t.expect('No reachable sessions need attention')
        t.wait(lambda: 'Exit Attention mode' not in t.text())
        t.expect('FAKE CODING SESSION')

        print('legacy terminals support explicit local review and require exact identity for shared Attention: passed')
    finally:
        t.close()
