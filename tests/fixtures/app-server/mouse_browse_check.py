"""Drive browsing, contextual actions and an embedded terminal with SGR mouse input."""
import json
from pathlib import Path
import os
import shutil
import subprocess
import sys
import tempfile

from pty_support import Terminal


def click(t, label, button=0, count=1):
    t.expect(label)
    t.text()
    height, width = t.dimensions
    for row in range(height):
        line = ''.join(t.cells.get((row, col), ' ') for col in range(width))
        if label in line:
            position = f'{button};{line.index(label) + 1};{row + 1}'
            t.send((f'\x1b[<{position}M\x1b[<{position}m' * count).encode())
            return
    raise AssertionError(f'No visible row contains {label!r}')


binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-pointer-') as directory:
    home = Path(directory)
    project = home / 'listed'
    project.mkdir()
    env = {**os.environ, 'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1'}
    for args in [('init', '-q'), ('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
                                 'commit', '--allow-empty', '-qm', 'Mouse fixture commit')]:
        subprocess.run(['git', '-C', project, *args], check=True, env=env)
    fake = home / 'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)
    (home / 'fake.json').write_text(json.dumps({'read_cwd': str(project), 'scroll_fixture': True}))
    config = home / 'config.toml'
    config.write_text('')
    t = Terminal([binary, '--config', str(config), '--codex-home', str(home),
                  '--codex-bin', str(fake), str(project)], env, start_in_sessions=False)
    try:
        t.expect_focus('Folders')
        click(t, 'Mouse fixture commit', button=2)
        click(t, 'Commit information')
        t.expect('No extended commit message.')
        click(t, '2 Files')
        t.expect('No file changes in this commit.')
        click(t, '3 Details')
        t.expect('Committer')
        t.send(b'\x1b')
        t.wait(lambda: 'Committer' not in t.text())
        click(t, '[Drawer]')
        t.expect_focus('Sessions')
        click(t, '? Actions')
        t.expect('Actions & shortcuts')
        t.send(b'focused')
        t.expect('Search: focused')
        click(t, 'Search within focused folder')
        t.expect('Search within folder')
        t.send(b'second')
        t.expect('┃second')
        t.expect('Results — ↑/↓ select · Enter opens folder')
        t.wait(lambda: '> Task second' in t.text())
        click(t, '> Task second', count=2)
        t.wait(lambda: 'Search within folder' not in t.text())
        click(t, 'Task second', button=2)
        t.expect('Actions & shortcuts')
        click(t, 'Session information')
        t.wait(lambda: 'Actions & shortcuts' not in t.text() and 'Session information' in t.text())
        t.send(b'\x1b[F')
        t.expect('Session ID second')
        t.send(b'\x1b')
        t.wait(lambda: 'Session information' not in t.text())
        click(t, 'Task first', count=2)
        t.expect('COMPOSER')
        click(t, '[Drawer]')
        t.wait(t.drawer_focused)
        click(t, '[Drawer]')
        click(t, 'Shift+F5 Edit')
        t.expect('Set up preview')
        t.send(b'\x1b')
        t.wait(lambda: 'Set up preview' not in t.text())
        t.send(b'x')
        t.expect_focus('Sessions')
        t.finish()
        assert b'\x1b[?1006l' in t.output
    finally:
        t.close()
print('mouse browsing, context actions, commit tabs, search, launch and preview setup: passed')
