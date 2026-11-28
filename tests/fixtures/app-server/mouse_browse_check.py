"""Drive browsing, contextual actions and an embedded terminal with SGR mouse input."""
import json
from pathlib import Path
import os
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
                  '--codex-bin', str(fake), str(project)], env, start_in_sessions=False)
    try:
        t.expect_focus('Folders')
        click(t, '> listed')
        click(t, 'Mouse fixture commit', button=2)
        click(t, 'Commit information')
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
        click(t, '2 Files')
        t.expect('No file changes in this commit.')
        click(t, '3 Details')
        t.expect('Committer')
        click(t, '[ Close ]')
        t.wait(lambda: 'Committer' not in t.text())
        t.send(b'z')
        t.expect('z Exit zoom')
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
        t.send(b'z')
        t.wait(lambda: 'z Exit zoom' not in t.text())
        click(t, '[Drawer]')
        t.expect_focus('Sessions')
        click(t, '? Actions')
        t.expect('Actions & shortcuts')
        t.send(b'focused')
        t.expect('Search: focused')
        click(t, 'Search within focused folder')
        t.expect('Search within folder')
        t.send(b'Task')
        t.expect('┃Task')
        t.expect('↑/↓ results · Enter or click opens · Esc cancels')
        t.expect('> Task first')
        click(t, 'Task second')
        t.expect('COMPOSER')
        assert json.loads((home / 'launch.json').read_text())['args'][-1] == 'second'
        t.send(b'\x02')
        t.expect('Open here')
        t.send(b'/second\r')
        t.expect('COMPOSER')
        assert len(list(home.glob('launch-*.json'))) == 1
        t.send(b'x')
        t.expect_focus('Sessions')
        inputs = home / 'terminal-input.bin'
        assert inputs.read_bytes() == b'x'
        inputs.unlink()
        click(t, 'Task second', button=2)
        t.expect('Actions & shortcuts')
        click(t, 'Session information')
        t.wait(lambda: 'Actions & shortcuts' not in t.text() and 'Session information' in t.text())
        for _ in range(30):
            report(t, 65, 120, 40)
        t.expect('Session ID second')
        click(t, '[ Close ]')
        t.wait(lambda: 'Session information' not in t.text())
        click(t, 'Task first', count=2)
        t.expect('COMPOSER')
        click(t, '[Drawer]')
        t.wait(t.drawer_focused)
        size = home / 'terminal-size.json'
        t.wait(lambda: json.loads(size.read_text())['columns'] == 179)
        # Drag the drawer's right border, then check the child sees its new size.
        report(t, 0, 60, 2)
        report(t, 32, 90, 2)
        report(t, 0, 90, 2, 'm')
        t.wait(lambda: json.loads(size.read_text())['columns'] == 149)
        # Focus loss cancels a captured divider before later motion arrives.
        report(t, 0, 90, 2)
        t.send(b'\x1b[O\x1b[I')
        report(t, 32, 110, 2)
        report(t, 0, 110, 2, 'm')
        report(t, 0, 94, 5)
        report(t, 0, 5, 5, 'm')
        report(t, 64, 94, 5)
        expected = b'\x1b[<0;3;4M\x1b[<0;1;4m\x1b[<64;3;4M'
        t.wait(lambda: inputs.exists() and expected in inputs.read_bytes())
        # Shift takes local selection ownership even while the child requests reports.
        report(t, 4, 94, 5)
        report(t, 36, 100, 5)
        report(t, 4, 100, 5, 'm')
        report(t, 65, 94, 5)
        t.wait(lambda: inputs.read_bytes().endswith(b'\x1b[<65;3;4M'))
        assert inputs.read_bytes() == expected + b'\x1b[<65;3;4M'
        assert t.drawer_focused()
        click(t, '[Drawer]')
        click(t, 'Shift+F5 Edit')
        t.expect('Set up preview')
        click(t, '[ Cancel ]')
        t.wait(lambda: 'Set up preview' not in t.text())
        t.send(b'x')
        t.expect_focus('Sessions')
        t.finish()
        assert b'\x1b[?1006l' in t.output
    finally:
        t.close()
print('mouse browsing, context actions, commit tabs, search, launch and preview setup: passed')
