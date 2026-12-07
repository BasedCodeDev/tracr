"""Observable browser interaction checks using synthetic metadata."""
import json
from pathlib import Path
import shutil
import sys
import tempfile
from pty_support import Terminal

binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-browse-') as tmp:
    home = Path(tmp)
    (home/'listed').mkdir()
    (home/'resume').mkdir()
    (home/'fake.json').write_text('{}')
    (home/'config.toml').write_text('')
    fake = home/'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)
    terminal = Terminal([binary, '--config', str(home/'config.toml'), '--codex-home', tmp, '--codex-bin', str(fake), str(home/'listed')])
    try:
        terminal.inspect('DIRECTORY MISMATCH')
        terminal.send(b'second')
        terminal.expect_focus('Sessions')
        terminal.expect('Task second')
        terminal.send(b'\x15')
        terminal.expect('Task first')
        terminal.inspect('ID: first')
        assert not (home/'launch.json').exists()
        terminal.action('Show archived sessions')
        terminal.send(b'archive')
        terminal.expect_focus('Sessions')
        terminal.send(b'\r')
        terminal.expect('Unarchive this session')
        assert not (home/'launch.json').exists()
        terminal.send(b'\x1b')
        terminal.expect_focus('Sessions')
        terminal.send(b'\x15')
        terminal.resize(25, 65)
        terminal.expect_focus('Sessions')
        terminal.resize(80, 240)
        terminal.expect('Task first')
        (home/'fake.json').write_text(json.dumps({'malformed': True}))
        terminal.action('Refresh sessions')
        terminal.expect('invalid provider data')
        terminal.expect('Task first')
        terminal.finish()
        print('search, archives, refresh, resize, partial inventory: passed')
    finally:
        terminal.close()
