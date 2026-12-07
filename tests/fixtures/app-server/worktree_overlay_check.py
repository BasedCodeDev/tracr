"""A full-screen coding terminal keeps its branch and dirty marker live."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from pty_support import Terminal, fixture_daemon

binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-worktree-overlay-') as directory:
    home = Path(directory)
    main = home / 'project'
    main.mkdir()
    checkout = home / 'listed'
    env = {**os.environ, 'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1'}

    def git(path, *args):
        subprocess.run(['git', '-C', str(path), *args], env=env, check=True, capture_output=True)

    git(main, 'init', '-qb', 'main')
    git(main, '-c', 'user.name=Test', '-c', 'user.email=t@example.invalid',
        'commit', '--allow-empty', '-qm', 'Initial')
    git(main, 'worktree', 'add', '-b', 'feature/overlay', str(checkout))
    executable = home / 'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), executable)
    executable.chmod(0o755)
    (home / 'fake.json').write_text(json.dumps({'report_size': True, 'read_cwd': str(checkout)}))
    fixture_daemon(home)
    terminal = Terminal([binary, '--codex-home', directory, '--codex-bin', str(executable), str(checkout)],
                        env, start_tab=None, keep_project_prompt=True)
    try:
        terminal.expect('Create agent project?')
        terminal.send(b'\x1b')
        terminal.wait(lambda: 'Create agent project?' not in terminal.text())
        terminal.expect_focus('Sessions')
        terminal.expect('Task first')
        terminal.inspect('ID: first')
        terminal.send(b'\r')
        terminal.expect('FAKE CODING SESSION')

        def label(value):
            def matches():
                row = terminal.line(0, 0, terminal.dimensions[1])
                has_frame = any(heading in row for heading in ('┏ Codex ━ ', '┌ Codex ─ '))
                return not has_frame and row.endswith(value)

            terminal.wait(matches)

        label('feature/overlay')
        size_report = home / 'terminal-size.json'

        def fullscreen_size():
            if not size_report.exists():
                return False
            size = json.loads(size_report.read_text())
            rows, columns = terminal.dimensions
            # Tracr reserves the final row for its terminal controls.
            return (size['rows'], size['columns']) == (rows - 1, columns)

        terminal.wait(fullscreen_size)
        (checkout / 'new.txt').write_text('untracked\n')
        label('feature/overlay *')
        git(checkout, 'add', 'new.txt')
        git(checkout, '-c', 'user.name=Test', '-c', 'user.email=t@example.invalid',
            'commit', '-qm', 'Clean')
        label('feature/overlay')
        git(checkout, 'switch', '-c', 'feature/renamed')
        label('feature/renamed')
        git(checkout, 'switch', '--detach')
        label('listed')
        git(checkout, 'switch', 'feature/overlay')
        label('feature/overlay')
        terminal.send(b'\x1b`')
        terminal.wait(terminal.workspace_visible)
        terminal.wait(fullscreen_size)
        terminal.send(b'\x1b')
        terminal.wait(lambda: not terminal.workspace_visible())
        label('feature/overlay')
        terminal.resize(30, 45)
        terminal.wait(fullscreen_size)
        label('feature/overlay')
        terminal.send(b'x')
        terminal.wait(lambda: 'FAKE CODING SESSION' not in terminal.text())
        terminal.finish()
    finally:
        terminal.close()
print('worktree session overlay: passed')
