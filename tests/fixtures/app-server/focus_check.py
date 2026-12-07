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
    for folder in (listed, outside):
        (folder / '.aiproj').mkdir()
        (folder / '.aiproj/project').write_text('version = 1\n')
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
        terminal.expect_focus('Sessions')
        terminal.expect(str(listed))
        terminal.send(b'\r')
        terminal.expect('FAKE CODING SESSION')
        report = home / 'terminal-size.json'
        terminal.wait(report.exists)
        original = json.loads(report.read_text())
        terminal.send(b'\x1b2')
        terminal.wait(terminal.workspace_visible)
        terminal.send(b'\x02')
        terminal.expect_focus('Sessions')
        assert json.loads(report.read_text()) == original
        terminal.send(b'\x1b')
        terminal.wait(lambda: not terminal.workspace_visible())
        terminal.send(b'x')
        terminal.expect('Task exited')
        terminal.finish()
    finally:
        terminal.close()

    for path in (outside, listed):
        terminal = Terminal(args + [str(path)], env)
        try:
            terminal.expect_focus('Sessions')
            terminal.expect(str(path))
            if path == outside:
                terminal.expect('No matching sessions')
                assert 'Task first' not in terminal.text()
            else:
                terminal.expect('Task first')
            terminal.finish()
        finally:
            terminal.close()
    # Tree zoom is stored per launch folder, independently of the selected Search result.
    terminal = Terminal(args + [str(outside)], env, start_tab='Projects')
    try:
        terminal.expect_focus('Projects')
        terminal.expect('Type to filter')
        terminal.action('Zoom into selected folder')
        terminal.expect('Type to filter · ' + str(outside))
        terminal.finish()
    finally:
        terminal.close()

    for explicit in [True, False]:
        for path, zoomed in [(listed, False), (outside, True), (listed, False)]:
            with chdir(path):
                terminal = Terminal(args + ([str(path)] if explicit else []), env,
                                    start_tab='Projects')
                try:
                    terminal.expect_focus('Projects')
                    if zoomed:
                        terminal.expect('Type to filter · ' + str(path))
                    else:
                        terminal.expect('Type to filter')
                        assert 'Type to filter · ' not in terminal.text()
                    terminal.finish()
                finally:
                    terminal.close()
print('Workspace scope, startup folder zoom persistence, and terminal size passed')
