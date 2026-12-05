"""Follow live Working changes nodes and inspect each checkout from main."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

from pty_support import Terminal

binary = str(Path(sys.argv[1]).resolve())
git_binary = shutil.which('git')
with tempfile.TemporaryDirectory(prefix='tracr-changes-') as tmp:
    root = Path(tmp)
    main = root / 'project'
    linked = root / 'linked'
    peer = root / 'peer'
    main.mkdir()
    env = {**os.environ, 'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1'}

    def git(checkout, *args):
        return subprocess.run(
            [git_binary, '-C', str(checkout), '-c', 'user.name=Test',
             '-c', 'user.email=test@example.invalid', *args],
            env=env, check=True, capture_output=True,
        )

    git(main, 'init', '-qb', 'main')
    (main / 'mixed.txt').write_text('base-version\n')
    (main / 'old.txt').write_text('recognizable rename\n')
    git(main, 'add', 'mixed.txt', 'old.txt')
    git(main, 'commit', '-qm', 'Base commit')
    git(main, 'worktree', 'add', '-qb', 'linked', str(linked))
    git(main, 'worktree', 'add', '--detach', str(peer))
    git(main, 'commit', '--allow-empty', '-qm', 'Main commit')
    (main / 'project-only.txt').write_text('project-only-content\n' * 24)
    for folder in ('one', 'two'):
        (main / folder).mkdir()
        (main / folder / 'same.txt').write_text('local\n')
    (main / 'binary.dat').write_bytes(b'\x00\xff')
    git(main, 'mv', 'old.txt', 'new.txt')
    (main / 'mixed.txt').write_text('only in index\n')
    git(main, 'add', 'mixed.txt')
    (main / 'mixed.txt').write_text('base-version\n')
    main_rows = [
        'binary.dat Untracked Binary',
        'mixed.txt Staged, Unstaged +0 −0',
        'old.txt → new.txt Staged +0 −0',
        'one/same.txt Untracked +1 −0',
        'project-only.txt Untracked +24 −0',
        'two/same.txt Untracked +1 −0',
    ]
    (linked / 'linked-only.txt').write_text('linked-only-content\n')
    (peer / 'peer-only.txt').write_text('peer-only-content\n')
    mixed = linked / 'mixed.txt'
    mixed.write_text('staged-version\n')
    git(linked, 'add', 'mixed.txt')
    mixed.write_text('first-worktree-version\n')

    # Delay or fail an explicitly requested linked-checkout status read. The
    # control files live outside the checkouts so they do not trigger a watch.
    wrapper = root / 'bin/git'
    wrapper.parent.mkdir()
    wrapper.write_text("""#!/usr/bin/env python3
import os
from pathlib import Path
import sys
import time

args = sys.argv[1:]
root = Path(os.environ['TRACR_CHANGES_FIXTURE'])
if 'status' in args and '-C' in args and Path(args[args.index('-C') + 1]) == root / 'linked':
    if (root / 'fail-status').exists():
        print('linked status unavailable', file=sys.stderr)
        sys.exit(1)
    if (root / 'delay-status').exists():
        (root / 'status-delayed').touch()
        while (root / 'delay-status').exists():
            time.sleep(.02)
git = os.environ['TRACR_CHANGES_REAL_GIT']
os.execv(git, [git, *args])
""")
    wrapper.chmod(0o755)

    fixture = root / 'catalog.json'
    session = json.loads(Path(__file__).parents[1].joinpath('sessions/catalog.json').read_text())['sessions'][0]
    session.update(cwd=str(main), archived=False)
    fixture.write_text(json.dumps({'sessions': [session]}))

    def label(checkout):
        return f'Working changes · {checkout.name}'

    client_env = {**env, 'PATH': f'{wrapper.parent}{os.pathsep}{env["PATH"]}',
                  'TRACR_CHANGES_FIXTURE': str(root), 'TRACR_CHANGES_REAL_GIT': git_binary}
    terminal = Terminal([binary, 'browse', '--fixture', str(fixture), str(main)], client_env)

    def locate(text):
        rows, cols = terminal.dimensions
        for row in range(rows):
            line = terminal.line(row, 0, cols)
            if text in line:
                return row, line.index(text)
        return None

    def click(text):
        row, col = locate(text)
        terminal.send(f'\x1b[<0;{col + 1};{row + 1}M\x1b[<0;{col + 1};{row + 1}m'.encode())

    def expect_selected(text, *, timeout=15):
        def selected():
            position = locate(text)
            return position is not None and terminal.line(position[0]).lstrip('┏┃│ ').startswith('>')
        terminal.wait(selected, timeout=timeout)

    def expect_selected_node(checkout):
        expect_selected(label(checkout))

    def select_node(checkout):
        node = label(checkout)
        terminal.expect(node)
        deadline = time.monotonic() + 15
        while True:
            # A cached node can be visible while Git refresh is still settling.
            if locate(node) is not None:
                click(node)
            try:
                expect_selected(node, timeout=.5)
                return
            except AssertionError:
                if time.monotonic() >= deadline:
                    raise

    def details_text():
        rows, cols = terminal.dimensions
        position = locate('┏Working changes') or locate('┌Working changes')
        if position is None:
            return ''
        top, start = position
        lines = (terminal.line(row, start, cols).strip('│┃ ') for row in range(top + 1, rows - 1))
        return ' '.join(' '.join(lines).split())

    def expect_details(text):
        terminal.wait(lambda: text in details_text())

    def open_dialog(key=b'i'):
        terminal.send(key)
        terminal.expect('╭ Working changes ')

    def dialog_text():
        position = locate('╭ Working changes ')
        if position is None:
            return ''
        top, left = position
        right = terminal.line(top).index('╮', left)
        lines = []
        for row in range(top + 1, terminal.dimensions[0]):
            line = terminal.line(row, left, right + 1)
            if not line.startswith('│'):
                break
            lines.append(line[1:-1].strip())
        return ' '.join(' '.join(lines).split())

    def expect_dialog(text):
        terminal.wait(lambda: text in dialog_text())

    def check_columns(narrow_width):
        long_name = 'renamed-' + 'long-path-' * 8 + 'tail.txt'
        git(main, 'mv', 'new.txt', long_name)
        original_width = terminal.dimensions[1]
        try:
            for width in (original_width, narrow_width):
                terminal.resize(40, width)

                def aligned():
                    pos = locate('binary.da')
                    if pos is None:
                        return False
                    row, path_col = pos
                    line = terminal.line(row)
                    header = terminal.line(row - 1)
                    state_col = header.find('State', path_col)
                    changes_col = header.find('Changes', state_col + 1)
                    if not (header.startswith('Path', path_col) and path_col < state_col < changes_col):
                        return False
                    mixed_pos = locate('mixed.txt')
                    if mixed_pos is None:
                        return False
                    mixed = terminal.line(mixed_pos[0])
                    return (line.startswith('Untracked', state_col)
                            and line.startswith('Binary', changes_col)
                            and mixed.startswith('mixed.txt', path_col)
                            and mixed.startswith('Staged,', state_col)
                            and mixed.startswith('+0 −0', changes_col)
                            and locate('old.txt') is not None
                            and 'tail.txt' in ''.join(terminal.line(i)[path_col:state_col].strip()
                                                      for i in range(row + 2, 39)))
                terminal.wait(aligned)
        finally:
            terminal.resize(40, original_width)
            git(main, 'mv', long_name, 'new.txt')

    def close_dialog():
        terminal.send(b'\x1b')
        terminal.wait(lambda: '╭ Working changes ' not in terminal.text())

    try:
        terminal.resize(40, 119)
        terminal.workspace_tab('Git')
        for checkout in (main, linked, peer):
            terminal.expect(label(checkout))

        main_row = locate('Main commit')[0]
        linked_row = locate(label(linked))[0]
        peer_row = locate(label(peer))[0]
        base_row = locate('Base commit')[0]
        assert main_row < locate(label(main))[0] < base_row < linked_row < peer_row
        assert '[main *]' in terminal.line(locate(label(main))[0] - 1)
        assert 'linked *]' in terminal.line(linked_row - 1)
        # The detached heading includes a full path and can occupy several rows.
        heading_col = terminal.line(linked_row + 1).index('[Detached HEAD]')
        heading = ''.join(terminal.line(row)[heading_col:].rstrip(' │┃')
                          for row in range(linked_row + 1, peer_row))
        assert heading.endswith('/peer'), heading
        assert all('○' in terminal.line(row) for row in (locate(label(main))[0], linked_row, peer_row))

        select_node(main)
        open_dialog()
        expect_dialog(' '.join(main_rows))
        check_columns(66)
        close_dialog()

        terminal.workspace_tab('Git')
        terminal.expect_focus('Git Worktrees')
        terminal.send(b'\x1b[F')
        expect_selected_node(peer)
        open_dialog(b'\r')
        expect_dialog('peer-only.txt Untracked +1 −0')
        assert 'linked-only.txt' not in dialog_text()
        close_dialog()
        expect_selected_node(peer)

        select_node(linked)
        terminal.action('Working changes information')
        terminal.expect('╭ Working changes ')
        expect_dialog('linked-only.txt Untracked +1 −0 mixed.txt Staged, Unstaged +1 −1')
        assert 'peer-only.txt' not in dialog_text()
        assert 'project-only.txt' not in dialog_text()
        click('mixed.txt')
        (linked / 'while-open.txt').write_text('still in the file list\n')
        expect_dialog('while-open.txt')

        # The flag itself is outside the watch roots. Refreshing the open
        # dialog must read Git and surface the failure without losing focus.
        (root / 'fail-status').touch()
        terminal.send(b'r')
        expect_dialog('linked status unavailable')
        (root / 'fail-status').unlink()
        terminal.send(b'r')
        expect_dialog('while-open.txt')
        (linked / 'while-open.txt').unlink()
        terminal.wait(lambda: 'while-open.txt' not in dialog_text())
        expect_dialog('linked-only.txt Untracked +1 −0 mixed.txt Staged, Unstaged +1 −1')
        close_dialog()
        # The background status monitor can observe the same injected error.
        # Refresh the graph before selecting the recovered checkout again.
        terminal.send(b'r')
        select_node(linked)

        # Switch away from a checkout with an outstanding status read while
        # keeping the browsed folder on main.
        terminal.resize(40, 220)
        (root / 'delay-status').touch()
        terminal.send(b'z')
        terminal.wait(lambda: (root / 'status-delayed').exists())
        terminal.expect('Loading working changes')
        select_node(peer)
        expect_details('> peer-only.txt Untracked +1 −0')
        (root / 'delay-status').unlink()
        terminal.send(b'\r')
        terminal.wait(lambda: '┏Working changes' in terminal.text())
        expect_details('> peer-only.txt Untracked +1 −0')
        assert 'mixed.txt' not in details_text()
        # A held Return reports a repeat before the next deliberate press.
        terminal.send(b'\x1b[13;1:2u')
        terminal.send(b'\x1b')
        terminal.expect_focus('Git Worktrees')
        expect_selected_node(peer)
        terminal.send(b'\r')
        terminal.wait(lambda: '┏Working changes' in terminal.text())
        terminal.send(b'\r')
        expect_details('+peer-only-content')
        terminal.send(b'\x1b')
        expect_details('> peer-only.txt Untracked +1 −0')

        select_node(main)
        # Read the path column independently: both names of a rename can wrap.
        expect_details('two/same.txt Untracked +1 −0')
        row, col = locate('binary.dat')
        state_col = terminal.line(row - 1).index('State', col)
        paths = ''.join(terminal.line(i)[col:state_col].strip() for i in range(row, row + 12))
        assert paths.replace(' ', '') == (
            'binary.datmixed.txtold.txt→new.txtone/same.txtproject-only.txttwo/same.txt'
        ), paths
        check_columns(125)

        select_node(linked)
        expect_details('> linked-only.txt Untracked +1 −0 mixed.txt Staged, Unstaged +1 −1')
        terminal.send(b'i\x1b[B\r')
        expect_details('-base-version +staged-version')
        terminal.send(b'\x1b[C')
        expect_details('-staged-version +first-worktree-version')
        mixed.write_text('second-worktree-version\n')
        expect_details('-staged-version +second-worktree-version')
        mixed.write_text('third-worktree-version\n')
        expect_details('-staged-version +third-worktree-version')

        git(linked, 'add', 'mixed.txt', 'linked-only.txt')
        expect_details('linked-only.txt Staged +1 −0 > mixed.txt Staged +1 −1')
        terminal.wait(lambda: 'Unstaged · mixed.txt' not in terminal.text())
        terminal.send(b'\r')
        expect_details('-base-version +third-worktree-version')
        git(linked, 'commit', '-qm', 'Clean linked commit')
        terminal.expect('Commit information')
        expect_selected('Clean linked commit')
        assert label(linked) not in terminal.text()
        assert label(main) in terminal.text()
        assert label(peer) in terminal.text()
        terminal.send(b'r')
        expect_selected('Clean linked commit')
        terminal.finish()
    finally:
        terminal.close()
print('live working changes, checkout isolation, file-list dialog, and zoomed diffs: passed')
