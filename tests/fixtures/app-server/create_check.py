"""New-session handoff and remembered-folder acceptance, isolated from real homes."""
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
from pty_support import Terminal

def expect_creation_folder(terminal, folder):
    # Long scratch paths wrap inside the modal while the workspace stays visible behind it.
    def shown():
        terminal.text()
        rows, columns = terminal.dimensions
        for row in range(rows):
            line = ''.join(terminal.cells.get((row, col), ' ') for col in range(columns))
            left = line.find('╭ New session ')
            if left >= 0:
                right = line.find('╮', left)
                if right < 0:
                    return False
                body = ''.join(terminal.cells.get((y, x), '') for y in range(row + 1, rows)
                               for x in range(left + 1, right))
                return ''.join(('Folder:' + str(folder)).split()) in ''.join(body.split())
        return False
    terminal.wait(shown)


binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-create-') as directory:
    root = Path(directory)
    project = root/'empty project $'
    project.mkdir()
    destination = root/'undiscovered'
    destination.mkdir()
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
    env = {**os.environ, 'XDG_STATE_HOME': str(state), 'GIT_CEILING_DIRECTORIES': str(root)}
    t = Terminal(args+[str(project)], env, start_tab='Projects')
    try:
        t.expect_focus('Projects')
        t.send(b'\x02')
        t.expect('New session in ' + str(project))
        t.send(b'n')
        t.expect('╭ New session ')
        expect_creation_folder(t, project)
        t.send(b'\x1b')
        t.wait(lambda: '╭ New session ' not in t.text())
        assert not any((h/'launch.json').exists() for h in homes)
        t.action('Create new session')
        t.expect('╭ New session ')
        t.send(b'\x1b[B\r')
        t.expect('FAKE CODING SESSION')
        launch = json.loads((homes[1]/'launch.json').read_text())
        assert launch['args'] == ['--cd', str(project), '--approve-for-me',
                                  '-c', 'tui.terminal_title=["session-id"]'], launch
        assert launch['cwd'] == str(project) and launch['home'] == str(homes[1]) and launch['foreground'], launch
        assert not (homes[0]/'launch.json').exists()
        t.wait(lambda: (homes[1]/'terminal-size.json').exists() and json.loads((homes[1]/'terminal-size.json').read_text())['columns'] == 240)
        saved = state/'tracr/browser-state.json'
        assert json.loads(saved.read_text())['folder'] == str(project)
        t.send(b'x')
        t.expect_focus('Projects')
        t.send(b'\x02')
        t.expect('New session in ' + str(project))
        t.send(b'n')
        t.expect('╭ New session ')
        expect_creation_folder(t, project)
        t.send(b'\x1b')
        t.wait(lambda: '╭ New session ' not in t.text())
        t.finish()
    finally:
        t.close()
    (homes[1]/'launch.json').unlink()
    single = [binary, '--config', str(config), '--codex-bin', str(fake), '--codex-home', str(homes[1])]
    t = Terminal(single+[str(project)], env)
    try:
        t.expect('New session in ' + str(project))
        t.create_session()
        t.expect('FAKE CODING SESSION')
        launch=json.loads((homes[1]/'launch.json').read_text())
        assert launch['args'][:3] == ['--cd', str(project), '--approve-for-me']
        assert launch['cwd'] == str(project)
        t.send(b'x')
        t.expect_focus('Projects')
        t.send(b'\x02')
        t.expect('New session in ' + str(project))
        (homes[1]/'launch.json').unlink()
        t.wait(lambda: '> New session' in t.text() and 'refreshing' not in t.text())
        t.send(b'\r')
        t.wait(lambda: (homes[1]/'launch.json').exists() or 'Wait for this source to finish loading' in t.text())
        if not (homes[1]/'launch.json').exists():
            t.inspect('ID: created')
            t.send(b'\r')
            t.wait(lambda: (homes[1]/'launch.json').exists())
        assert 'resume' in json.loads((homes[1]/'launch.json').read_text())['args']
        t.expect('FAKE CODING SESSION')
        t.send(b'x')
        t.expect_focus('Projects')
        t.send(b'\x02')
        t.expect('New session in ' + str(project))
        def choose_destination():
            t.send(b'n')
            t.expect('╭ New session ')
            expect_creation_folder(t, project)
            t.send(b'\t')
            t.expect('>[ Choose folder… ]')
            t.send(b'\r')
            t.expect('╭ Choose folder ')
            t.send(b'\x15' + str(destination).encode())
            t.expect(destination.name)
            t.send(b'\r')
            t.expect('>[ Use this folder ]')
            t.send(b'\r')
            expect_creation_folder(t, destination)

        choose_destination()
        t.send(b'\x1b')
        t.wait(lambda: '╭ New session ' not in t.text())
        t.expect('New session in ' + str(project))
        t.expect('> New session')
        choose_destination()
        fake.chmod(0o644)
        try:
            t.send(b'\r')
            t.expect('Could not start session')
            expect_creation_folder(t, destination)
        finally:
            fake.chmod(0o755)
        t.send(b'\r')
        t.expect('FAKE CODING SESSION')
        launch = json.loads((homes[1]/'launch.json').read_text())
        assert launch['cwd'] == str(destination), launch
        # Choosing a one-off launch destination leaves the selected workspace open.
        assert json.loads(saved.read_text())['folder'] == str(project)
        t.send(b'x')
        t.expect_focus('Projects')
        t.finish()
    finally:
        t.close()
    for extra in ([], [str(root/'missing')]):
        t = Terminal(single+extra, env, start_tab=None)
        try:
            t.expect_focus('Projects')
            if extra:
                t.expect('Folder not found')
                assert not t.mode_focused('Sessions')
            else:
                t.expect(str(project))
                t.confirm_workspace()
                t.expect('New session in ' + str(project))
            t.finish()
        finally:
            t.close()
    assert json.loads(saved.read_text())['folder'] == str(project)
    for content in [None, 'invalid']:
        if content is None:
            saved.unlink()
        else:
            saved.write_text(content)
        t = Terminal(args, env, start_tab='Projects')
        try:
            t.expect_focus('Projects')
            if content:
                t.expect('Invalid browser state')
            t.confirm_workspace()
            t.expect('New session in ' + os.getcwd())
            t.finish()
        finally:
            t.close()
        assert json.loads(saved.read_text())['folder'] == os.getcwd()
    print('Workspace session creation, configuration, resume, failure and startup folder passed')
