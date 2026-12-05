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
    main = root / 'directory-with-a-long-name-for-checking-checkout-headers' / 'project'
    linked = root / 'linked'
    peer = root / 'peer'
    main.mkdir(parents=True)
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
    (main / 'suppressed').mkdir()
    (main / 'suppressed/tracked.txt').write_text('base\n')
    git(main, 'add', 'mixed.txt', 'old.txt', 'suppressed/tracked.txt')
    git(main, 'commit', '-qm', 'Base commit')
    git(main, 'worktree', 'add', '-qb', 'linked', str(linked))
    git(main, 'worktree', 'add', '--detach', str(peer))
    git(main, 'commit', '--allow-empty', '-qm', 'Main commit')
    (main / 'project-only.txt').write_text('project-only-content\n' * 24)
    for folder in ('one', 'two'):
        (main / folder).mkdir()
        (main / folder / 'same.txt').write_text('local\n')
    (main / '.git/info/exclude').write_text('cache/\nsuppressed/\n*.log\n')
    (main / 'cache/deep').mkdir(parents=True)
    (main / 'cache/deep/secret.txt').write_text('content-outside-ignored-inventory\n')
    (linked / 'local.log').write_text('ignored alone is clean\n')
    (main / 'binary.dat').write_bytes(b'\x00\xff')
    git(main, 'mv', 'old.txt', 'new.txt')
    (main / 'mixed.txt').write_text('only in index\n')
    git(main, 'add', 'mixed.txt')
    (main / 'mixed.txt').write_text('base-version\n')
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

    client_env = {**env, 'HOME': str(root), 'PATH': f'{wrapper.parent}{os.pathsep}{env["PATH"]}',
                  'TRACR_CHANGES_FIXTURE': str(root), 'TRACR_CHANGES_REAL_GIT': git_binary}
    terminal = Terminal([binary, 'browse', '--fixture', str(fixture), str(main)], client_env)

    def screen_lines():
        terminal.text()
        rows, cols = terminal.dimensions
        return [''.join(terminal.cells.get((row, col), ' ') for col in range(cols))
                for row in range(rows)]

    def locate(text, lines=None):
        for row, line in enumerate(lines if lines is not None else screen_lines()):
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

    def header(*, dialog=False, focused=False, lines=None):
        corners = [('╭', '╮')] if dialog else [('┏', '┓')]
        if not dialog and not focused:
            corners.append(('┌', '┐'))
        if lines is None:
            lines = screen_lines()
        for left, right in corners:
            suffix = ' Working changes ' + right
            position = locate(suffix, lines)
            if position is None:
                continue
            row, end = position
            line = lines[row]
            start = line.rfind(left, 0, end)
            if start >= 0:
                return row, start, line[start:end + len(suffix)]
        return None

    def expect_header(checkout, *, dialog, elided=False):
        def matches():
            position = header(dialog=dialog)
            if not position:
                return False
            title = position[2][1:].split(' Working changes ')[0].rstrip('─━').strip()
            path = '~/' + checkout.relative_to(root).as_posix()
            if elided:
                prefix, separator, suffix = title.partition('…')
                return (separator and prefix.startswith('~') and path.startswith(prefix)
                        and suffix.endswith('/' + checkout.name) and path.endswith(suffix))
            return title == path
        terminal.wait(matches)

    def details_text():
        screen = screen_lines()
        position = header(lines=screen)
        if position is None:
            return ''
        top, start, _ = position
        lines = (line[start:].strip('│┃ ') for line in screen[top + 1:-1])
        return ' '.join(' '.join(lines).split())

    def expect_details(text):
        terminal.wait(lambda: text in details_text())

    def open_dialog(key=b'i'):
        terminal.send(key)
        terminal.wait(lambda: header(dialog=True))

    def dialog_text():
        screen = screen_lines()
        position = header(dialog=True, lines=screen)
        if position is None:
            return ''
        top, left, _ = position
        right = screen[top].index('╮', left)
        lines = []
        for row in screen[top + 1:]:
            line = row[left:right + 1]
            if not line.startswith('│'):
                break
            lines.append(line[1:-1].strip())
        return ' '.join(' '.join(lines).split())

    def expect_dialog(text):
        terminal.wait(lambda: text in dialog_text())

    def check_tree(narrow_width, dialog):
        original = terminal.dimensions[1]
        content = dialog_text if dialog else details_text
        long_name = 'renamed-' + 'long-path-' * 8 + 'tail.txt'
        git(main, 'mv', 'new.txt', long_name)
        try:
            terminal.wait(lambda: 'tail.txt' in content() and 'new.txt' not in content())
            assert 'project-only.txt Untracked +24 −0' in content(), content()
            assert 'binary.dat Untracked Binary' in content(), content()
            if not dialog:
                terminal.send(b'i')
            terminal.send(b'\x1b[H')
            terminal.wait(lambda: '> ▾ Tracked' in content())
            terminal.send(b'\x1b[B')
            terminal.wait(lambda: '> mixed.txt' in content())
            terminal.send(b'\x1b[B')
            for width in (original, narrow_width):
                terminal.resize(40, width)
                expect_header(main, dialog=dialog, elided=not dialog or width == narrow_width)
                terminal.wait(lambda: 'old.txt →' in content() and 'tail.txt' in content().replace(' ', ''))
                text = content()
                assert '…' in text and 'one/' in text and 'two/' in text, text
                assert '1 file' in text and '+1 −0' in text, text
            terminal.resize(40, original)
            terminal.send(b'\x1b[H\r')
            terminal.wait(lambda: '▸ Tracked' in content() and 'mixed.txt' not in content())
            click('▾ one/')
            terminal.wait(lambda: '▸ one/' in content() and '▾ two/' in content())
            click('▾ Untracked')
            terminal.wait(lambda: '▸ Untracked' in content() and 'same.txt' not in content())
            if not dialog:
                terminal.expect(f'{label(main)} · 6 files')
            click('▸ Ignored')
            terminal.wait(lambda: '▸ cache/' in content() and 'deep/' not in content())
            terminal.send(b'\x1b[B\x1b[C')
            terminal.wait(lambda: '▸ deep/' in content() and 'secret.txt' not in content())
            click('▸ deep/')
            terminal.wait(lambda: 'secret.txt Ignored —' in content())
            terminal.send(b'\x1b[B\r')
            terminal.wait(lambda: 'cache/deep/secret.txt' in content())
            assert 'content-outside-ignored-inventory' not in content()
            added = main / 'cache/deep/added.log'
            added.write_text('new ignored file\n')
            # Wait for an observable live status update while Ignored stays expanded.
            click('▸ Untracked')
            (main / 'project-only.txt').write_text('another line\n')
            terminal.wait(lambda: 'project-only.txt Untracked +1 −0' in content())
            assert 'added.log' not in content(), content()
            click('▾ Untracked')
            terminal.wait(lambda: '▸ Untracked' in content())
            click('secret.txt')
            terminal.wait(lambda: 'cache/deep/secret.txt' in content())
            terminal.send(b'r')
            terminal.wait(lambda: 'added.log' in content() and 'cache/deep/secret.txt' in content())
            added.unlink()
            click('▾ deep/')
            terminal.wait(lambda: 'secret.txt' not in content())
            click('▸ deep/')
            terminal.wait(lambda: 'secret.txt Ignored —' in content() and 'added.log' not in content())
            assert '▸ Tracked' in content() and '▸ Untracked' in content()
            terminal.send(b'\x1b[H')
            terminal.wait(lambda: '> ▸ Tracked' in content())
            terminal.send(b'\x1b[B')
            terminal.wait(lambda: '> ▸ Untracked' in content())
            terminal.send(b'\x1b[B')
            terminal.wait(lambda: '> ▾ Ignored' in content())
            terminal.send(b'\x1b[D')
            terminal.wait(lambda: '▸ Ignored' in content() and 'secret.txt' not in content())
            click('▸ Untracked')
            terminal.wait(lambda: '▸ one/' in content())
            click('▸ one/')
            terminal.send(b'\x1b[B')
            terminal.wait(lambda: 'one/same.txt' in content())
            terminal.send(b'\x1b[B')
            terminal.wait(lambda: '> ▾ two/' in content())
            terminal.send(b'\x1b[B')
            terminal.wait(lambda: 'two/same.txt' in content())
            (main / 'project-only.txt').write_text('project-only-content\n' * 24)
            if not dialog:
                terminal.send(b'\x1b')
        finally:
            terminal.resize(40, original)
            git(main, 'mv', long_name, 'new.txt')

    def close_dialog():
        terminal.send(b'\x1b')
        terminal.wait(lambda: not header(dialog=True))

    try:
        terminal.resize(40, 119)
        terminal.workspace_tab('Git')
        for checkout in (main, linked, peer):
            terminal.expect(label(checkout))

        # Branch status and working changes finish loading independently.
        terminal.expect('[⑃ main *]')
        main_row = locate('Main commit')[0]
        linked_row = locate(label(linked))[0]
        peer_row = locate(label(peer))[0]
        base_row = locate('Base commit')[0]
        assert main_row < locate(label(main))[0] < base_row < linked_row < peer_row
        assert '[⑃ main *]' in terminal.line(locate(label(main))[0] - 1), terminal.text()
        assert 'linked *]' in terminal.line(linked_row - 1), terminal.text()
        # The detached heading includes a full path and can occupy several rows.
        heading_col = terminal.line(linked_row + 1).index('[Detached HEAD]')
        heading = ''.join(terminal.line(row)[heading_col:].rstrip(' │┃')
                          for row in range(linked_row + 1, peer_row))
        assert heading.endswith('/peer'), heading
        assert all('○' in terminal.line(row) for row in (locate(label(main))[0], linked_row, peer_row))

        select_node(main)
        open_dialog()
        expect_dialog('mixed.txt Staged, Unstaged +0 −0')
        check_tree(66, True)
        close_dialog()

        terminal.workspace_tab('Git')
        terminal.expect_focus('Git Worktrees')
        terminal.send(b'\x1b[F')
        expect_selected_node(peer)
        open_dialog(b'\r')
        expect_header(peer, dialog=True)
        expect_dialog('peer-only.txt Untracked +1 −0')
        assert 'linked-only.txt' not in dialog_text()
        close_dialog()
        expect_selected_node(peer)

        select_node(linked)
        terminal.action('Working changes information')
        terminal.wait(lambda: header(dialog=True))
        expect_dialog('mixed.txt Staged, Unstaged +1 −1')
        assert 'peer-only.txt' not in dialog_text()
        assert 'project-only.txt' not in dialog_text()
        click('mixed.txt')
        expect_dialog('> mixed.txt Staged, Unstaged +1 −1')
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
        expect_dialog('> mixed.txt Staged, Unstaged +1 −1')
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
        expect_header(peer, dialog=False)
        expect_details('> peer-only.txt Untracked +1 −0')
        (root / 'delay-status').unlink()
        terminal.send(b'\r')
        terminal.wait(lambda: header(focused=True))
        expect_details('> peer-only.txt Untracked +1 −0')
        assert 'mixed.txt' not in details_text()
        # A held Return reports a repeat before the next deliberate press.
        terminal.send(b'\x1b[13;1:2u')
        terminal.send(b'\x1b')
        terminal.expect_focus('Git Worktrees')
        expect_selected_node(peer)
        terminal.send(b'\r')
        terminal.wait(lambda: header(focused=True))
        terminal.send(b'\r')
        expect_details('+peer-only-content')
        terminal.send(b'\x1b')
        expect_details('> peer-only.txt Untracked +1 −0')

        select_node(main)
        expect_details('mixed.txt')
        check_tree(125, False)

        select_node(linked)
        expect_details('mixed.txt')
        terminal.send(b'i\r')
        expect_details('-base-version +staged-version')
        terminal.send(b'\x1b[C')
        expect_details('-staged-version +first-worktree-version')
        mixed.write_text('second-worktree-version\n')
        expect_details('-staged-version +second-worktree-version')
        mixed.write_text('third-worktree-version\n')
        expect_details('-staged-version +third-worktree-version')

        git(linked, 'add', 'mixed.txt', 'linked-only.txt')
        expect_details('> mixed.txt Staged +1 −1')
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
        (linked / 'suppressed/tracked.txt').write_text('changed inside ignored directory\n')
        terminal.send(b'r')
        select_node(linked)
        expect_details('tracked.txt Unstaged +1 −1')
        terminal.finish()
    finally:
        terminal.close()
print('live working changes, checkout isolation, file-list dialog, and zoomed diffs: passed')
