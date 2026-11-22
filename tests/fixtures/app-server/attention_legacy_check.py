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

from pty_support import Terminal, terminal_runtime

F5 = b'\x1b[15~'
NEXT = b'\x1b~'
DRAWER = b'\x1b`'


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
    turns = {'first': [completed('old-first', 'Review the first checkout.')]}

    def settings(second=idle, **extra):
        pending = home / 'fake.next.json'
        pending.write_text(json.dumps(dict(
            db_folders={id: str(path) for id, path in folders.items()},
            live_threads=dict(first=idle, second=second),
            live_metadata={id: dict(cwd=str(path), name=f'Legacy {id}') for id, path in folders.items()},
            attention_turns=turns,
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

        settings(second=working)
        t.send(DRAWER + b'o')
        t.expect('Open sessions (2)')
        t.expect('working')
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
        assert 'Launch checkout preview?' not in t.text()
        print('legacy worktree identity, completed-turn routing, and shared preview approval: passed')
    finally:
        t.close()
