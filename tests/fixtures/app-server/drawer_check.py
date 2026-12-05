"""Workspace overlay, input ownership, picker, and live PTY sizing."""
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from pty_support import Terminal

binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-drawer-') as directory:
    root = Path(directory)
    project = root / 'project'
    project.mkdir()
    subprocess.run(['git', 'init', '-q', project], check=True)
    subprocess.run(['git', '-C', project, '-c', 'user.name=Fixture',
                    '-c', 'user.email=test@example.invalid', 'commit',
                    '--allow-empty', '-qm', 'Workspace fixture commit'], check=True)
    # Keep the asynchronous project-setup prompt out of the shortcut sequence.
    (project / '.aiproj').mkdir()
    (project / '.aiproj' / 'project').write_text('version = 1\n')
    config = root / 'config.toml'
    config.write_text('')
    fake = root / 'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)
    (root / 'fake.json').write_text(json.dumps({
        'report_size': True, 'scroll_fixture': True, 'read_cwd': str(project),
    }))
    t = Terminal([binary, '--config', str(config), '--codex-bin', str(fake),
                  '--codex-home', str(root), str(project)], start_tab=None)
    toggle = b'\x1b`'
    try:
        t.expect_focus('Folders')
        t.send(b'\x1b~')
        t.expect('╭ Activity panel (0)')
        t.expect('No open sessions')
        t.send(b'`')
        t.wait(lambda: '╭ Activity panel' not in t.text())
        t.expect_focus('Folders')
        t.send(toggle)
        t.send(b'\x1b')
        t.expect_focus('Search')
        t.send(b'\x1b1')
        t.expect_focus('Folders')
        t.send(b'\t\x1b[Z')
        t.expect_focus('Folders')
        t.expect('╭ Workspace')
        # Wait for discovery to enable Git before testing its numbered shortcut.
        t.workspace_tab('Git')
        t.send(b'\x1b1')
        t.expect_focus('Folders')
        t.send(b'\x1b3')
        t.expect('Workspace fixture commit')
        t.send(b'z')
        t.expect('Commit information')
        t.resize(21, 55)
        t.send(b'\t')
        t.expect('Commit information')
        t.send(b'z')
        t.expect_focus('Git Worktrees')
        # Discovery briefly invalidates create actions while refreshing the checkout.
        for _ in range(20):
            t.send(b'w')
            try:
                t.wait(lambda: 'Create worktree' in t.text(), timeout=.5)
                break
            except AssertionError:
                pass
        t.expect('project/.worktrees/')
        t.send(b'`')  # The branch field accepts a literal backtick.
        t.expect('`')
        t.send(b'\x1b')
        t.resize(80, 240)
        t.send(b'\x1b1')
        t.expect_focus('Folders')
        t.action('Create new session')
        t.expect('╭ New session ')
        t.send(b'\r')
        t.wait(lambda: (root / 'launch.json').exists())
        t.expect('COMPOSER')
        t.expect('[Workspace]')
        launch = json.loads((root / 'launch.json').read_text())
        def size():
            return json.loads((root / 'terminal-size.json').read_text())
        inputs = root / 'terminal-input.bin'
        t.send(toggle + toggle + b'v')
        t.wait(lambda: inputs.exists() and inputs.read_bytes() == b'v')
        # Direct entry must consume each shortcut before it can reach the child.
        for chord, pane in [(b'\x1b!', 'Folders'), (b'\x1b[50;4u', 'Search'),
                            (b'\x1b[51:163;4u', 'Git Worktrees')]:
            t.send(chord)
            t.expect_focus(pane)
            t.send(chord)
            t.expect_focus(pane)
            t.send(toggle)
            t.wait(lambda: '╭ Workspace' not in t.text())
        t.send(b'k')
        t.wait(lambda: inputs.read_bytes() == b'vk')
        t.send(b'\x1b[96;4u')
        t.expect('╭ Activity panel')
        t.send(b'\x1b@')
        t.expect('╭ Activity panel')
        assert '╭ Workspace' not in t.text()
        t.send(b'\x1b')
        t.wait(lambda: '╭ Activity panel' not in t.text())
        t.expect('COMPOSER')
        t.send(toggle)
        t.expect('╭ Workspace')
        t.send(b'\x1b1')
        t.expect_focus('Folders')
        t.action('Create new session')
        t.expect('╭ New session ')
        t.expect('╭ Workspace')
        t.send(b'\x1b')
        t.wait(lambda: '╭ New session ' not in t.text())
        t.expect('┏Folders')
        t.send(b'`')
        t.wait(lambda: '┏Folders' not in t.text() and '╭ Workspace' in t.text())
        t.send(b'`')
        t.wait(lambda: '╭ Workspace' not in t.text())
        t.send(b'a`')
        t.wait(lambda: inputs.exists() and inputs.read_bytes() == b'vka`')
        for rows, cols in [(80, 240), (30, 100), (16, 40)]:
            t.resize(rows, cols)
            t.wait(lambda: size()['columns'] == cols and size()['rows'] == rows - 1)
            previous = inputs.read_bytes() if inputs.exists() else b''
            t.send(toggle)
            t.expect('╭ Workspace')
            t.send(b'\x1b1\x1b[B')
            t.send(b'\x1b~')
            t.expect('╭ Activity panel')
            t.send(b'\x1b')
            t.wait(lambda: '╭ Activity panel' not in t.text())
            t.expect_focus('Folders')
            t.send(b'`')
            t.wait(lambda: '┏Folders' not in t.text() and '╭ Workspace' in t.text())
            t.send(b'`')
            t.wait(lambda: '╭ Workspace' not in t.text())
            assert size()['pid'] == launch['pid']
            assert size()['columns'] == cols and size()['rows'] == rows - 1
            t.send(b'a')
            t.wait(lambda: inputs.exists() and inputs.read_bytes() == previous + b'a')
        # Click the terminal footer. Input is now owned by the menu.
        t.send(f'\x1b[<0;2;{rows}M\x1b[<0;2;{rows}m'.encode())
        t.expect('╭ Workspace')
    finally:
        t.close()
