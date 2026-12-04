"""Inline PTYs, background/reattach, independent launches and explicit shutdown."""
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
from pty_support import Terminal

binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-inline-') as directory:
    home = Path(directory)
    executable = home / 'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), executable)
    executable.chmod(0o755)
    (home/'fake.json').write_text(json.dumps({'report_size': True, 'read_cwd': str(home/'listed')}))
    (home/'resume').mkdir()
    (home/'listed').mkdir()
    command = [binary, '--codex-home', directory, '--codex-bin', str(executable), str(home/'listed')]
    terminal = Terminal(command)
    other = None
    try:
        terminal.inspect('ID: first')
        terminal.send(b'\r')
        terminal.wait(lambda: (home/'launch.json').exists())
        first = json.loads((home/'launch.json').read_text())
        terminal.expect('FAKE CODING SESSION')
        assert 'Alt+F' not in terminal.text()
        assert 'Ctrl+B Browser' not in terminal.text()
        assert os.tcgetpgrp(terminal.master) == terminal.child.pid
        def size(pid=first['pid']):
            return json.loads((home/f'terminal-size-{pid}.json').read_text())
        terminal.wait(lambda: (home/'terminal-size.json').exists() and size()['columns'] == 240)
        initial_columns = 240
        terminal.resize(40, 160)
        # Tracr reserves the last row for its terminal controls.
        terminal.wait(lambda: size()['columns'] == 160 and size()['rows'] == 39)
        terminal.send(b'\x1b`')
        terminal.expect_focus('Search')
        terminal.expect_action('Toggle Workspace menu')
        assert terminal.line(0, 0, 19) == 'FAKE CODING SESSION'
        assert size()['columns'] == 160
        assert size()['rows'] == 39
        terminal.send(b'\x1b')
        terminal.wait(lambda: '╭ Workspace' not in terminal.text())

        # The Workspace footer button opens the same modal at narrower sizes.
        terminal.resize(30, 100)
        footer = terminal.line(29, 0, 100)
        col = footer.index('[Workspace]') + 2
        terminal.send(f'\x1b[<0;{col};30M\x1b[<0;{col};30m'.encode())
        terminal.expect_focus('Search')
        assert terminal.line(0, 0, 19) == 'FAKE CODING SESSION'
        terminal.wait(lambda: size()['columns'] == 100 and size()['rows'] == 29)
        terminal.workspace_tab('Folders')
        terminal.send(b'\x1b')
        terminal.expect('▸ ')
        terminal.expect_focus('Search')
        terminal.send(b'\x1b')
        terminal.wait(lambda: '╭ Workspace' not in terminal.text())
        terminal.send(f'\x1b[<0;{col};30M\x1b[<0;{col};30m'.encode())
        terminal.expect_focus('Search')
        terminal.send(b'\x1b')
        terminal.wait(lambda: '╭ Workspace' not in terminal.text())

        terminal.resize(80, 240)
        terminal.wait(lambda: size()['columns'] == initial_columns)
        terminal.send(b'\x02')
        terminal.expect_focus('Search')
        terminal.expect('? Actions')
        other = Terminal(command)
        other.inspect('ID: first')
        other.send(b'\r')
        other.expect('FAKE CODING SESSION')
        assert json.loads((home/'launch.json').read_text())['pid'] == first['pid']
        assert len(list(home.glob('launch-*.json'))) == 1
        other.resize(35, 180)
        other.wait(lambda: size()['columns'] == 180)
        other.send(b'\x02')
        other.expect_focus('Search')
        other.send(b'\r')
        other.wait(lambda: '╭ Workspace' not in other.text())
        assert len(list(home.glob('launch-*.json'))) == 1
        other.send(b'\x02q')
        other.wait(lambda: other.child.poll() is not None)
        assert other.child.returncode == 0
        os.kill(first['pid'], 0)
        terminal.send(b'\r')
        terminal.wait(lambda: '╭ Workspace' not in terminal.text())
        terminal.resize(70, 220)
        terminal.wait(lambda: size()['columns'] == 220)
        terminal.resize(80, 240)
        terminal.wait(lambda: size()['columns'] == initial_columns)
        terminal.send(b'\x02')
        terminal.expect_focus('Search')
        # Start another session, leaving the first terminal running.
        terminal.send(b'/second\r')
        terminal.wait(lambda: json.loads((home/'launch.json').read_text())['pid'] != first['pid'])
        second = json.loads((home/'launch.json').read_text())
        terminal.wait(lambda: size(second['pid'])['pid'] == second['pid'] and size(second['pid'])['columns'] == initial_columns)
        terminal.expect('FAKE CODING SESSION')
        terminal.send(b'\x02')
        terminal.expect_focus('Search')
        terminal.send(b'\x1b~')
        terminal.expect('Activity panel (2)')
        terminal.expect('Open · Task')
        terminal.send(b'\r')
        terminal.wait(lambda: 'Activity panel (' not in terminal.text() and 'FAKE CODING SESSION' in terminal.text())
        terminal.wait(lambda: '╭ Workspace' not in terminal.text())
        terminal.send(b'\x02\x1b~')
        terminal.expect('Activity panel (')
        terminal.send(b'\r')
        terminal.expect('FAKE CODING SESSION')
        terminal.send(b'\x02')
        terminal.expect_focus('Search')
        terminal.send(b'\x1b~')
        terminal.expect('Activity panel (2)')
        terminal.send(b'\x1b[3~')
        terminal.expect('Stop the selected Codex sessions?')
        terminal.send(b'\x1b')
        terminal.wait(lambda: 'Stop the selected Codex sessions?' not in terminal.text())
        terminal.expect('Activity panel (2)')
        for launch in (first, second): os.kill(launch['pid'], 0)
        terminal.select_open_session('Task second')
        terminal.send(b'\r')
        terminal.wait(lambda: '╭ Workspace' not in terminal.text() and 'FAKE CODING SESSION' in terminal.text())
        terminal.send(b'x')
        terminal.wait(lambda: not Path(f'/proc/{second["pid"]}').exists())
        terminal.wait(lambda: 'FAKE CODING SESSION' not in terminal.text())
        terminal.send(b'\x1b~')
        terminal.expect('Activity panel (1)')
        terminal.send(b'\x1b')
        terminal.wait(lambda: 'Activity panel (' not in terminal.text())
        terminal.send(b'\x02q')
        terminal.wait(lambda: terminal.child.poll() is not None)
        assert terminal.child.returncode == 0
        os.kill(first['pid'], 0)
        print('inline terminals: passed')
    finally:
        terminal.close()
        if other is not None: other.close()
