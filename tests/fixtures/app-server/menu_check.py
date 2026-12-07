"""Action menu keyboard routing and terminal rendering with an isolated provider."""
import json
from pathlib import Path
import shutil
import sys
import tempfile
from pty_support import Terminal

binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-menu-') as tmp:
    home = Path(tmp)
    (home/'listed').mkdir()
    (home/'resume').mkdir()
    (home/'fake.json').write_text('{}')
    (home/'config.toml').write_text('')
    fake = home/'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)
    t = Terminal([binary, '--config', str(home/'config.toml'), '--codex-home', tmp, '--codex-bin', str(fake), str(home/'listed')])
    try:
        t.inspect('DIRECTORY MISMATCH')
        t.send(b'?')
        t.expect('Actions & shortcuts')
        t.expect('Enter run')
        t.send(b'jkzzzz')
        t.expect('Search: jkzzzz')
        t.expect('No matching actions')
        t.send(b'\r')
        t.expect('Actions & shortcuts')
        assert not (home/'launch.json').exists()
        t.send(b'\x15SESSION INFORMATION')
        t.expect('Session information')
        t.send(b'\r')
        t.expect('Copy information')
        t.send(b'i')
        t.wait(lambda: 'Session information' not in t.text())
        t.send(b'?')
        t.expect('Search:')
        t.send(b'\x1b[F')  # Shared general actions follow the session actions.
        t.expect('Show archived sessions')
        assert not (home/'launch.json').exists()
        t.send(b'\x1b')
        t.wait(lambda: 'Actions & shortcuts' not in t.text())
        t.inspect('ID: first')
        t.send(b'?')
        t.expect('Actions & shortcuts')
        t.resize(15, 36)
        t.send(b'\x1b[F')
        t.expect('Show archived sessions')
        t.send(b'\x1b[H')
        t.expect('Open session')
        t.send(b'Refresh')
        t.expect('Search: Refresh')
        t.expect('Refresh sessions')
        t.expect('Esc clear')
        t.send(b'\x1b')
        t.expect('Esc close')
        t.expect('Actions & shortcuts')
        t.expect('Open session')
        assert 'Search: Refresh' not in t.text()
        t.send(b'\x1b')
        t.wait(lambda: 'Actions & shortcuts' not in t.text())
        t.resize(40, 160)
        t.send(b'?')
        t.expect('Actions & shortcuts')
        t.send(b'Search sessions')
        t.expect('Search: Search sessions')
        t.send(b'\r\r')  # Search: queued Enter must not select a result.
        t.expect_focus('Sessions')
        t.expect('┏ Search')
        assert not (home/'launch.json').exists()
        t.send(b'second')
        t.expect('Task second')
        t.send(b'\x15\x02')
        t.expect('Task first')
        t.action('Open session')  # Resume explicitly through menu.
        t.wait(lambda: (home/'launch.json').exists())
        assert json.loads((home/'launch.json').read_text())['args'][-1] == 'first'
        t.send(b'x')
        t.wait(lambda: 'FAKE CODING SESSION' not in t.text())
        t.expect_focus('Projects')
        t.action('Quit tracr')
        t.wait(lambda: t.child.poll() is not None)
        assert t.child.returncode == 0
        print('menu navigation, disabled action, resize, search, resume and quit: passed')
    finally:
        t.close()
