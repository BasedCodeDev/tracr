"""New-session handoff and remembered-folder acceptance, isolated from real homes."""
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
from pty_support import Terminal

binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-create-') as directory:
    root = Path(directory)
    project = root/'empty project $'
    project.mkdir()
    state = root/'state'
    config = root/'config.toml'
    config.write_text('')
    fake = root/'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)
    homes = [root/'one', root/'two']
    for home in homes:
        home.mkdir()
        (home/'fake.json').write_text(json.dumps({'report_size': True, 'read_cwd': str(project)}))
    args = [binary, '--config', str(config), '--codex-bin', str(fake)]
    for home in homes:
        args += ['--codex-home', str(home)]
    env = {**os.environ, 'XDG_STATE_HOME': str(state)}
    t = Terminal(args+[str(project)], env)
    try:
        t.expect('Create new session')
        assert 'All sessions' not in t.text()
        t.send(b'\x1b`'); t.expect_focus('Folders')
        t.send(b'n')
        t.expect('Choose harness')
        t.wait(lambda: not t.drawer_focused())
        t.send(b'\x1b')
        t.wait(lambda: 'Choose harness' not in t.text())
        assert not any((h/'launch.json').exists() for h in homes)
        assert t.line(0).startswith('┌Folders')
        t.expect('Create new session')
        t.send(b'\x1b`');t.expect_focus('Folders')
        t.action('Create new session');t.expect('Choose harness')
        t.send(b'\x1b[B\r')
        t.wait(lambda: (homes[1]/'launch.json').exists())
        launch = json.loads((homes[1]/'launch.json').read_text())
        assert launch['args'] == ['--cd', str(project), '--approve-for-me',
                                  '-c', 'tui.terminal_title=["session-id"]'], launch
        assert launch['cwd'] == str(project) and launch['home'] == str(homes[1]) and launch['foreground'], launch
        assert not (homes[0]/'launch.json').exists()
        t.expect('FAKE CODING SESSION')
        t.wait(lambda: (homes[1]/'terminal-size.json').exists() and json.loads((homes[1]/'terminal-size.json').read_text())['columns'] == 240)
        saved = state/'tracr/browser-state.json'
        assert json.loads(saved.read_text())['folder'] == str(project)
        t.send(b'x')
        t.wait(lambda: 'exited: Success' in t.text())
        t.expect('New session')
        t.inspect('ID: created')
        assert '> New session' in t.text()
        t.send(b'\x1b[H')
        t.expect('> [ Create new session · n ]')
        t.send(b'\r')
        t.expect('Choose harness')
        t.send(b'\x1b');t.wait(lambda:'Choose harness' not in t.text())
        t.send(b'\x1b[B')
        t.expect('> New session')
        t.send(b'n')
        t.expect('Choose harness')
        t.send(b'\x1b');t.wait(lambda:'Choose harness' not in t.text())
        t.finish()
    finally:
        t.close()
    # A single configured harness creates directly even in a nonempty folder.
    (homes[1]/'launch.json').unlink()
    single=[binary,'--config',str(config),'--codex-bin',str(fake),'--codex-home',str(homes[1]),str(project)]
    t=Terminal(single,env)
    try:
        t.inspect('ID: created')
        t.send(b'\x1b[H')
        t.expect('> [ Create new session · n ]')
        t.send(b'\r')
        t.wait(lambda:(homes[1]/'launch.json').exists())
        launch=json.loads((homes[1]/'launch.json').read_text())
        assert launch['args'] == ['--cd', str(project), '--approve-for-me',
                                  '-c', 'tui.terminal_title=["session-id"]']
        assert launch['cwd'] == str(project)
        t.expect('FAKE CODING SESSION')
        assert 'Choose harness' not in t.text()
        t.wait(lambda: not t.drawer_focused())
        t.wait(lambda:json.loads((homes[1]/'terminal-size.json').read_text())['columns']==240)
        t.send(b'x');t.wait(lambda:'exited: Success' in t.text() and 'FAKE CODING SESSION' not in t.text())
        t.inspect('ID: created')
        # Folder Return resumes the sole session directly.
        (homes[1]/'launch.json').unlink()
        t.send(b'\x1b`');t.expect_focus('Folders');t.send(b'\r')
        t.wait(lambda:(homes[1]/'launch.json').exists())
        resumed=json.loads((homes[1]/'launch.json').read_text())
        assert 'resume' in resumed['args'], resumed
        t.expect('FAKE CODING SESSION')
        t.wait(lambda:json.loads((homes[1]/'terminal-size.json').read_text())['columns']==240)
        t.send(b'x');t.wait(lambda:'exited: Success' in t.text() and 'FAKE CODING SESSION' not in t.text())

        t.inspect('ID: created')
        t.send(b'\x1b`');t.expect_focus('Folders')
        fake.chmod(0o644)
        try:
            t.send(b'n');t.expect('Could not start session:')
            t.wait(lambda: not t.drawer_focused())
        finally:
            fake.chmod(0o755)
        t.finish()
    finally:t.close()
    # Plain invocation restores the folder; explicit path overrides it.
    for extra, expected in [([], 'ID: created'), ([str(root/'missing')], 'Create new session')]:
        t = Terminal(args+extra, env)
        try:
            t.inspect(expected) if expected.startswith('ID:') else t.expect(expected)
            if extra:
                t.send(b'\r\r')
                t.expect('Cannot create a session')
            t.finish()
        finally:
            t.close()
    assert json.loads(saved.read_text())['folder'] == str(root/'missing')
    # First launch uses the caller cwd, and a corrupt file falls back nonfatally.
    for content in [None, 'invalid']:
        if content is None:
            saved.unlink()
        else:
            saved.write_text(content)
        t = Terminal(args, env, start_in_sessions=False)
        try:
            t.expect('Create new session')
            if content: t.expect('Invalid browser state')
            t.finish()
        finally:
            t.close()
        assert json.loads(saved.read_text())['folder'] == os.getcwd()
    print('creation, source picker, refresh selection and startup state: passed')
