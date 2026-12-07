"""Verify workspace choice, project boundaries, and scoped Sessions search."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from pty_support import Terminal


def git(path, *args):
    subprocess.run(['git', '-C', path, *args], check=True, stdout=subprocess.DEVNULL)


def repository(path, title):
    path.mkdir()
    git(path, 'init', '-q')
    git(path, '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
        'commit', '--allow-empty', '-qm', title)


def session(number, path, title):
    return dict(key=dict(provider='codex', source_id='fixture', native_id=str(number)),
                cwd=str(path), title=title, created_at=number, updated_at=number,
                archived=False)


def wait_screen(terminal, present, absent=()):
    def matches():
        screen = terminal.text()
        return all(item in screen for item in present) and all(item not in screen for item in absent)
    terminal.wait(matches)


def expect_recovery(terminal, pane):
    terminal.action('Recover unlinked or unknown sessions')
    terminal.expect('╭ Session recovery')
    terminal.expect('Recovery candidate session')
    terminal.send(b'\x1b')
    terminal.wait(lambda: '╭ Session recovery' not in terminal.text())
    terminal.expect_focus(pane)


binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-workspace-') as directory:
    root = Path(directory)
    repo, linked = root / 'orchard', root / 'orchard-worktree'
    repository(repo, 'Orchard base change')
    git(repo, 'worktree', 'add', '-qb', 'topic', linked)
    nested = repo / 'embedded'
    repository(nested, 'Embedded repository change')
    plain = root / 'qJn'
    plain.mkdir()
    missing = root / 'missing-location'
    catalog = root / 'catalog.json'
    catalog.write_text(json.dumps({'sessions': [
        session(1, repo, 'Orchard main session'),
        session(2, linked, 'Orchard topic session'),
        session(3, nested, 'Embedded repository session'),
        session(4, plain, 'Plain workspace session'),
        session(5, missing, 'Recovery candidate session'),
    ]}))
    env = {**os.environ, 'GIT_CEILING_DIRECTORIES': str(root)}
    config = root / 'config.toml'
    config.write_text('')
    command = [binary, '--config', str(config), '--fixture', str(catalog)]
    t = Terminal(command, env, start_tab=None, size=(38, 180))
    try:
        wait_screen(t, ('┏Open Workspace',), ('┏Git Worktrees', '┏Sessions', 'Create agent project?'))
        for unavailable in (b'\x1b[50;6u', b'\x1b[51;6u'):
            t.send(unavailable)
            wait_screen(t, ('┏Open Workspace', 'Open a workspace first'), ('┏Sessions', 'Create agent project?'))
        expect_recovery(t, 'Open Workspace')

        # Filtering matches the root directory name case-insensitively.
        t.send(b'Qjn')
        wait_screen(t, ('Open Workspace · Filter: Qjn', '> qJn'), ('┏Sessions',))
        t.send(b'x\r')
        t.expect('No matching projects')
        t.send(b'\x7f')
        t.wait(lambda: '> qJn' in t.text() and 'No matching projects' not in t.text())
        t.confirm_workspace()
        wait_screen(t, ('┏Sessions', 'Plain workspace session'), ('Orchard main session', '┏Git Worktrees'))
        t.send(b'\x1b3')
        t.expect_focus('Sessions')
        expect_recovery(t, 'Sessions')
    finally:
        t.close()

    t = Terminal([*command, str(linked)], env, start_tab=None, size=(38, 180))
    try:
        wait_screen(t, ('┏Sessions', 'Orchard main session', 'Orchard topic session'),
                    ('Embedded repository session', 'Plain workspace session'))
        t.expect('New session in ' + str(linked))
        t.send(b'/topic')
        wait_screen(t, ('Orchard topic session',), ('Orchard main session', 'Embedded repository session'))
        t.send(b'\x02\x1b1')
        t.expect_focus('Open Workspace')
        t.send(b'qjn')
        t.expect('Open Workspace · Filter: qjn')
        t.send(b'\x1b')
        t.wait(lambda: 'Open Workspace · Filter:' not in t.text())
        t.send(b'\x1b')
        wait_screen(t, ('┏Sessions', 'Orchard topic session'), ('Orchard main session', 'Plain workspace session'))
        t.send(b'/\x15\x02')

        t.send(b'\x1b[96;6u')
        t.expect('╭ Activity panel')
        t.send(b'\x1b[51;6u')
        wait_screen(t, ('┏Git Worktrees', 'Orchard base change'), ('╭ Activity panel', '┏Sessions'))
        t.workspace_tab('Sessions')
        t.expect('Orchard main session')
        t.send(b'\x1b~')
        t.expect('╭ Activity panel')
        t.send(b'\x1b2')
        wait_screen(t, ('┏Sessions',), ('╭ Activity panel',))
    finally:
        t.close()

    t = Terminal([*command, str(nested)], env, start_tab=None, size=(38, 180))
    try:
        wait_screen(t, ('┏Sessions', 'Embedded repository session'), ('Orchard main session', 'Orchard topic session'))
        t.workspace_tab('Git')
        t.expect('Embedded repository change')
    finally:
        t.close()

    t = Terminal([*command, str(missing)], env, start_tab=None, size=(38, 180))
    try:
        wait_screen(t, ('┏Open Workspace', 'Folder not found', 'missing-location'), ('┏Sessions',))
    finally:
        t.close()

print('Workspace launch, project scope, Sessions search, mode shortcuts and recovery passed')
