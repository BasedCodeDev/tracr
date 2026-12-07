"""Drive browsing, contextual actions and an embedded terminal with SGR mouse input."""
import json
from pathlib import Path
import os
import select
import shutil
import subprocess
import sys
import tempfile

from pty_support import Terminal


def position(t, label):
    t.expect(label)
    t.text()
    height, width = t.dimensions
    for row in range(height):
        line = ''.join(t.cells.get((row, col), ' ') for col in range(width))
        if label in line:
            return line.index(label) + 1, row + 1
    raise AssertionError(f'No visible row contains {label!r}')


def report(t, button, x, y, kind='M'):
    t.send(f'\x1b[<{button};{x};{y}{kind}'.encode())


def click(t, label, button=0, count=1):
    x, y = position(t, label)
    for _ in range(count):
        report(t, button, x, y)
        report(t, button, x, y, 'm')


binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-pointer-') as directory:
    home = Path(directory)
    project = home / 'listed'
    project.mkdir()
    env = {**os.environ, 'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1'}
    for args in [('init', '-q'), ('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
                                 'commit', '--allow-empty', '-qm', 'Mouse fixture commit')]:
        subprocess.run(['git', '-C', project, *args], check=True, env=env)
    oid = subprocess.check_output(['git', '-C', project, 'rev-parse', 'HEAD'], env=env, text=True).strip()
    copy = home / 'wl-copy'
    copy.write_text('#!/bin/sh\ncat > "$TRACR_FIXTURE_CLIPBOARD"\n')
    copy.chmod(0o755)
    clipboard = home / 'clipboard.txt'
    env.update(PATH=str(home) + os.pathsep + env['PATH'], WAYLAND_DISPLAY='test-clipboard',
               TRACR_FIXTURE_CLIPBOARD=str(clipboard))
    fake = home / 'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)
    (home / 'fake.json').write_text(json.dumps({'read_cwd': str(project), 'scroll_fixture': True, 'review_mouse': True, 'report_size': True}))
    config = home / 'config.toml'
    config.write_text('')
    t = Terminal([binary, '--config', str(config), '--codex-home', str(home),
                  '--codex-bin', str(fake), str(project)], env, start_tab='Projects')
    try:
        t.expect_focus('Projects')
        t.workspace_tab('Git')
        t.resize(40, 70)
        click(t, 'Mouse fixture commit', button=2)
        click(t, 'Commit information')
        t.expect('No file changes in this commit.')
        click(t, '2 Info')
        t.expect('No extended commit message.')
        t.send(b'\t')
        t.expect(f'{oid[:12]} >[ ⧉ ]')
        t.send(b'\r')
        t.expect('Commit hash copied')
        assert clipboard.read_text() == oid
        t.send(b'\t\r')
        t.expect('Commit details copied')
        assert 'Mouse fixture commit' in clipboard.read_text()
        x, y = position(t, oid[:12])
        report(t, 0, x + 16, y)
        report(t, 0, x + 16, y, 'm')
        t.expect('Commit hash copied')
        assert clipboard.read_text() == oid
        click(t, '1 Files')
        t.expect('No file changes in this commit.')
        click(t, '3 Details')
        t.expect('Committer')
        click(t, '[ Close ]')
        t.wait(lambda: 'Committer' not in t.text())
        t.resize(80, 240)
        t.expect('Commit information')
        clipboard.unlink()
        x, y = position(t, oid[:12])
        report(t, 0, x + 16, y)
        report(t, 0, x + 16, y, 'm')
        t.expect('Commit hash copied')
        assert clipboard.read_text() == oid
        t.expect_focus('Commit information')
        clipboard.unlink()
        t.send(b'\r')
        t.wait(lambda: clipboard.exists() and clipboard.read_text() == oid)
        t.workspace_tab('Search')
        t.expect_focus('Sessions')
        click(t, 'New worktree')
        t.expect('Starting commit:')
        t.send(b'\x1b')
        t.wait(lambda: 'Starting commit:' not in t.text())
        click(t, 'New session')
        t.expect_creation_dialog()
        t.send(b'\x1b')
        t.wait(lambda: 'choose worktree' not in t.text() and '╭ New session ' not in t.text())
        click(t, '[ ] Deep search')
        t.expect('[x] Deep search')
        t.send(b'Task')
        t.expect('Task first')
        click(t, '[x] Deep search')
        t.send(b'\x15')
        click(t, '? Actions')
        t.expect('Actions & shortcuts')
        t.send(b'search sess')
        t.expect('Search: search sess')
        click(t, 'Search sessions')
        t.expect_focus('Sessions')
        t.send(b'Task')
        t.expect('Task first')
        click(t, 'Task second', count=2)
        t.wait(lambda: 'COMPOSER' in t.text() and not t.workspace_visible())
        assert json.loads((home / 'launch.json').read_text())['args'][-1] == 'second'
        t.send(b'\x02')
        t.expect_focus('Sessions')
        t.send(b'\x15second\r')
        t.wait(lambda: 'COMPOSER' in t.text() and not t.workspace_visible())
        assert len(list(home.glob('launch-*.json'))) == 1
        t.send(b'x')
        t.expect('Task exited: Success')
        t.workspace_tab('Search')
        inputs = home / 'terminal-input.bin'
        t.wait(lambda: inputs.exists() and inputs.read_bytes() == b'x')
        inputs.unlink()
        t.send(b'\x02')
        t.expect('Task second')
        click(t, 'Task second', button=2)
        t.expect('Actions & shortcuts')
        click(t, 'Session information')
        t.wait(lambda: 'Actions & shortcuts' not in t.text() and 'Session information' in t.text())
        for _ in range(30):
            report(t, 65, 120, 40)
        t.expect('Session ID second')
        click(t, '[ Close ]')
        t.wait(lambda: 'Session information' not in t.text())
        t.send(b'\x15')
        click(t, 'Task first', count=2)
        t.wait(lambda: 'COMPOSER' in t.text() and not t.workspace_visible())
        click(t, '[Workspace]')
        t.wait(t.workspace_visible)
        size = home / 'terminal-size.json'
        t.wait(lambda: json.loads(size.read_text())['columns'] == t.dimensions[1])
        # A click outside the Workspace menu belongs to the overlay.
        before = inputs.read_bytes() if inputs.exists() else b''
        report(t, 0, 2, 5)
        report(t, 0, 2, 5, 'm')
        t.send(b'\x1b')
        t.wait(lambda: not t.workspace_visible())
        assert (inputs.read_bytes() if inputs.exists() else b'') == before
        # The full-size child receives mouse coordinates after dismissal.
        report(t, 0, 94, 5)
        report(t, 0, 94, 5, 'm')
        report(t, 64, 94, 5)
        expected = b'\x1b[<0;94;5M\x1b[<0;94;5m\x1b[<64;94;5M'
        t.wait(lambda: inputs.exists() and expected in inputs.read_bytes())
        click(t, 'Shift+F5 Edit')
        t.expect('Set up preview')
        click(t, '[ Cancel ]')
        t.wait(lambda: 'Set up preview' not in t.text())
        t.send(b'x')
        t.expect('Task exited: Success')
        t.workspace_tab('Search')
        t.finish()
        # finish can observe process exit before reading its final terminal reset.
        while select.select([t.master], [], [], 0)[0]:
            t.output.extend(os.read(t.master, 65536))
        assert b'\x1b[?1006l' in t.output
    finally:
        t.close()
print('mouse browsing, context actions, commit tabs, search, launch and preview setup: passed')
