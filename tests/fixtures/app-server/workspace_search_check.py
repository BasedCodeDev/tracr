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


def wait_screen(terminal, pane, present=(), absent=()):
    def matches():
        screen = terminal.text()
        return (terminal.mode_focused(pane) and all(item in screen for item in present)
                and all(item not in screen for item in absent))
    terminal.wait(matches)


def check_hints(terminal, tabs):
    row, before = terminal.workspace_header()
    positions = [terminal.tab_column(before, tab) for tab in tabs]
    assert None not in positions and '[1]' not in before
    terminal.send(b'\x1b[57443;3u')  # Kitty left Alt press.
    terminal.wait(lambda: '[1]' in terminal.line(row))
    after = terminal.line(row)
    for number in range(1, 4):
        hint = f'[{number}]'
        if number <= len(tabs):
            col = after.index(tabs[number - 1], positions[number - 1]) + len(tabs[number - 1])
            assert after[col:col + 4].strip() == hint, after
            assert terminal.tab_column(after, tabs[number - 1]) == positions[number - 1]
        else:
            assert hint not in after, after
    terminal.send(b'\x1b[57443;3:3u')  # Release.
    terminal.wait(lambda: terminal.workspace_header() == (row, before))


def check_header_path(terminal, last_tab, path):
    _, line = terminal.workspace_header()
    start = line.index(']', terminal.tab_column(line, last_tab)) + 2
    field = line[start:line.rindex('╮')]
    path = str(path)
    expected = path if len(path) <= len(field) else '…' + path[len(path) - len(field) + 1:]
    assert field.endswith(expected), line
    return expected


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
        wait_screen(t, 'Projects', (), ('Create agent project?',))
        t.send(b'\x1b~')
        t.expect('╭ Activity panel')
        t.send(b'\x1b')
        wait_screen(t, 'Projects', (), ('╭ Activity panel',))
        t.send(b'\x1b[27u')
        check_hints(t, ['Projects'])
        for unavailable in (b'\x1b[50;6u', b'\x1b[51;6u'):
            t.send(unavailable)
            wait_screen(t, 'Projects', ('Open a workspace first',), ('Create agent project?',))
        footer = next(line for line in t.screen_rows.values() if '? Actions' in line and '╰' in line)
        assert 'Open a workspace first' in footer, footer
        expect_recovery(t, 'Projects')

        # Filtering matches the root directory name case-insensitively.
        t.send(b'Qjn')
        wait_screen(t, 'Projects', ('Filter: Qjn', '> qJn'))
        assert t.workspace_header()[1].rstrip().endswith(str(plain) + '╮')
        t.send(b'x\r')
        t.expect('No matching projects')
        t.send(b'\x7f')
        t.wait(lambda: '> qJn' in t.text() and 'No matching projects' not in t.text())
        t.confirm_workspace()
        wait_screen(t, 'Sessions', ('Plain workspace session',), ('Orchard main session',))
        check_hints(t, ['Projects', 'Sessions'])
        t.send(b'\x1b3')
        t.expect_focus('Sessions')
        expect_recovery(t, 'Sessions')
    finally:
        t.close()

    t = Terminal([*command, str(linked)], env, start_tab=None, size=(38, 180))
    try:
        wait_screen(t, 'Sessions', ('Orchard main session', 'Orchard topic session'),
                    ('Embedded repository session', 'Plain workspace session'))
        t.expect('New worktree')
        def actions_position():
            return next((y, line.index('? Actions')) for y, line in t.screen_rows.items()
                        if '╰' in line and '? Actions' in line)
        actions = actions_position()
        check_hints(t, ['Projects', 'Sessions', 'Git'])
        check_header_path(t, 'Git', repo)
        t.resize(38, 58)
        t.expect_focus('Sessions')
        assert check_header_path(t, 'Git', repo).startswith('…')
        t.resize(38, 180)
        t.send(b'\x04')
        t.expect('[ ] Deep search')
        t.send(b'\t ')
        t.expect('[x] Deep search')
        t.send(b'\r\x1b[Z')
        t.expect('[ ] Deep search')
        t.send(b'\x1b[Btopic')
        wait_screen(t, 'Sessions', ('Orchard topic session',), ('Orchard main session', 'Embedded repository session'))
        t.send(b'\x1b1')
        t.expect_focus('Projects')
        t.send(b'qjn')
        t.expect('Filter: qjn')
        assert actions_position() == actions
        t.send(b'\x1b')
        t.wait(lambda: not t.workspace_visible())
        t.send(b'\x1b2')
        wait_screen(t, 'Sessions', ('Orchard topic session',), ('Orchard main session', 'Plain workspace session'))
        t.send(b'\x15')

        t.send(b'\x1b[96;6u')
        t.expect('╭ Activity panel')
        t.send(b'\x1b[51;6u')
        wait_screen(t, 'Git Worktrees', ('Orchard base change',), ('╭ Activity panel',))
        assert actions_position() == actions
        t.workspace_tab('Sessions')
        t.expect('Orchard main session')
        t.send(b'\x1b~')
        t.expect('╭ Activity panel')
        t.send(b'\x1b2')
        wait_screen(t, 'Sessions', (), ('╭ Activity panel',))
    finally:
        t.close()

    t = Terminal([*command, str(nested)], env, start_tab=None, size=(38, 180))
    try:
        wait_screen(t, 'Sessions', ('Embedded repository session',), ('Orchard main session', 'Orchard topic session'))
        t.workspace_tab('Git')
        t.expect('Embedded repository change')
    finally:
        t.close()

    t = Terminal([*command, str(missing)], env, start_tab=None, size=(38, 180))
    try:
        wait_screen(t, 'Projects', ('Folder not found', 'missing-location'))
    finally:
        t.close()

print('Workspace launch, project scope, Sessions search, mode shortcuts and recovery passed')
