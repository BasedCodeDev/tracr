"""Move a hosted session from its open-terminal row, keeping the client alive."""
import fcntl
import os
import tempfile
from pathlib import Path

from pty_support import stop_terminal_host
from release_support import fixture, terminal, state


with tempfile.TemporaryDirectory(prefix='tracr-hosted-move-') as tmp:
    root = Path(tmp)
    old, new = root / 'old', root / 'new'
    old.mkdir()
    new.mkdir()
    session_id = '01a20206-cc1c-7902-b7de-aaaaa1234567'
    home = fixture(root, old, 'Hosted chat', hosted_client=True, attached=True,
                   session_id=session_id)
    directory = home / 'thread-writer-locks'
    directory.mkdir()
    with (directory / (session_id + '.lock')).open('w') as writer:
        # Model a separate daemon retaining its native writer throughout the move.
        fcntl.flock(writer, fcntl.LOCK_EX)
        t = terminal(root, old, [home])
        try:
            t.send(b'\x1b~')
            t.select_open_session('Hosted chat')
            t.send(b'\r')
            t.expect('DISPOSABLE IDLE CODEX TERMINAL')
            pid = int((home / 'terminal-started').read_text())
            t.send(b'\x02')
            t.workspace_tab('Search')
            t.expect('Hosted chat')
            history = home / 'sessions' / 'fixture.jsonl'
            original = history.read_bytes()
            def move_from_search(window, destination):
                window.action('Move session')
                window.expect('Review move')
                window.send(b'\t' + str(destination).encode() + b'\r')
                window.expect('Move through the loaded session')
                window.send(b'\r')
                window.expect('Session relinked and verified.')
                assert state(home)['cwd'] == str(destination)
                assert history.read_bytes() == original
                os.kill(pid, 0)
                assert not (home / 'terminal-closed').exists()

            move_from_search(t, new)
            # The hosted PTY still belongs to the launch folder. A fresh window
            # there sees the terminal row while the saved chat is listed in new.
            other = terminal(root, old, [home])
            try:
                other.expect('idle · Hosted chat')
                move_from_search(other, old)
            finally:
                other.close()
        finally:
            t.close()
            stop_terminal_host()
