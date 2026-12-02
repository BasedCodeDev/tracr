"""Retired Attention shortcuts leave both live views and local previews in place."""
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from pty_support import Terminal


PICKER = b'\x1bg'
OLD_KEYS = (b'\x1b~', b'\x1b[96;4u', b'\x1b[18~')
F5 = b'\x1b[15~'


def resume(window, thread):
    window.send(b'/' + thread.encode())
    window.expect(f'Task {thread}')
    window.send(b'\r')
    window.expect(f'COMPOSER {thread}')


binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-retired-attention-') as directory, ExitStack() as cleanup:
    home = Path(directory)
    checkout = home / 'listed'
    checkout.mkdir()
    subprocess.run(['git', 'init', '-q', str(checkout)], check=True, capture_output=True)
    (checkout / '.aiproj').mkdir()
    (checkout / '.aiproj/launcher').write_text(
        """command = ["/bin/sh", "-c", "echo $$ > preview.next; mv preview.next preview.pid; exec /bin/sleep 60"]\n"""
    )
    fake = Path(__file__).with_name('fake.py')
    config = home / 'config.toml'
    config.touch()
    (home / 'fake.json').write_text(json.dumps(dict(
        read_cwd=str(checkout),
        scroll_fixture=True,
        shared_update=True,
        attention_terminal_marker=True,
        live_threads=dict(
            first=dict(type='idle'),
            second=dict(type='active', activeFlags=['waitingOnApproval']),
        ),
    )))
    command = [binary, '--config', str(config), '--codex-home', str(home),
               '--codex-bin', str(fake), str(checkout)]
    first = Terminal(command)
    cleanup.callback(first.close)
    resume(first, 'first')
    second = Terminal(command)
    cleanup.callback(second.close)
    resume(second, 'second')

    first.send(PICKER)
    first.expect('Active sessions (')
    for key in OLD_KEYS:
        first.send(key)
    first.expect('Active sessions (')
    first.send(b'\x1b')
    first.wait(lambda: 'Active sessions (' not in first.text())
    first.expect('COMPOSER first')
    second.expect('COMPOSER second')
    assert 'No reachable sessions' not in first.text()
    assert len(list(home.glob('launch-*.json'))) == 2

    first.send(F5)
    first.expect('Launch checkout preview?')
    first.send(b'\r')
    first.expect('Preview running')
    pid_file = checkout / 'preview.pid'
    first.wait(pid_file.is_file)
    pid = int(pid_file.read_text())
    first.send(b'\x1b')
    first.wait(lambda: 'Preview running' not in first.text())
    for key in OLD_KEYS:
        first.send(key)
    first.send(b'b')
    first.expect('SHARED-UPDATE-1')
    second.send(b'b')
    second.expect('SHARED-UPDATE-1')
    os.kill(pid, 0)
    first.send(F5)
    first.expect('Preview running')
    assert int(pid_file.read_text()) == pid
    first.send(F5)
    first.wait(lambda: 'Preview running' not in first.text() and not Path(f'/proc/{pid}').exists())

    for window in (first, second):
        window.send(b'x')
        window.expect('Task exited: Success')
        window.expect('╭ Workspace')
        window.finish()
print('retired Attention shortcuts, manual sessions, and independent checkout preview: passed')
