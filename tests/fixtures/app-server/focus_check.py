"""Folder focus, scoped search, startup defaults and live terminal resizing."""
from contextlib import chdir
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
from pty_support import Terminal

binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-folder-focus-') as directory:
    home = Path(directory)
    listed = home/'listed'
    listed.mkdir()
    outside = home/'outside'
    outside.mkdir()
    fake = home/'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)
    (home/'fake.json').write_text(json.dumps({'read_cwd': str(listed), 'report_size': True}))
    config = home/'config.toml'
    config.write_text('')
    args = [binary, '--config', str(config), '--codex-home', str(home), '--codex-bin', str(fake)]
    env = {**os.environ, 'XDG_STATE_HOME': str(home/'state')}
    terminal = Terminal(args+[str(listed)], env)
    try:
        terminal.inspect('ID: first')
        terminal.expect('Folder search')
        terminal.expect(str(listed))
        terminal.send(b'\r')
        terminal.expect('FAKE CODING SESSION')
        report = home / 'terminal-size.json'
        terminal.wait(report.exists)
        original = json.loads(report.read_text())
        terminal.send(b'\x1b`')
        terminal.expect('╭ Workspace')
        terminal.send(b'\x02')
        terminal.expect('Folder search')
        assert json.loads(report.read_text()) == original
        terminal.send(b'\x1b`x')
        terminal.expect('Task exited')
        terminal.finish()
    finally:
        terminal.close()

    for path in (outside, listed):
        terminal = Terminal(args + [str(path)], env)
        try:
            terminal.expect('Folder search')
            terminal.expect(str(path))
            if path == outside:
                terminal.expect('No matching sessions')
                terminal.send(b'\x07')
                terminal.expect('Global search')
            terminal.expect('Task first')
            terminal.finish()
        finally:
            terminal.close()
    # Tree zoom is stored per launch folder, independently of Global search.
    terminal = Terminal(args + [str(outside)], env, start_in_sessions=False)
    try:
        terminal.expect_focus('Folders · ')
        terminal.send(b'z')
        terminal.wait(lambda: '┏Folders━' in terminal.text())
        terminal.finish()
    finally:
        terminal.close()

    for explicit in [True, False]:
        for path, zoomed in [(listed, True), (outside, False), (listed, True)]:
            with chdir(path):
                terminal = Terminal(args + ([str(path)] if explicit else []), env,
                                    start_in_sessions=False)
                try:
                    terminal.expect_focus('Folders · ' if zoomed else 'Folders━')
                    if zoomed:
                        terminal.expect(str(path))
                    terminal.finish()
                finally:
                    terminal.close()
print('Workspace scope, startup folder zoom persistence, and terminal size passed')
