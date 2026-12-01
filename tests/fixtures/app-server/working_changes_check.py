"""Zoomed Git inspects live changes and keeps each checkout isolated."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from pty_support import Terminal

binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-changes-') as tmp:
    root = Path(tmp)
    main = root / 'project'
    linked = root / 'linked'
    main.mkdir()
    env = {**os.environ, 'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1'}

    def git(*args):
        return subprocess.run(
            ['git', '-C', str(main), '-c', 'user.name=Test',
             '-c', 'user.email=test@example.invalid', *args],
            env=env, check=True, capture_output=True,
        )

    git('init', '-qb', 'main')
    mixed = main / 'mixed.txt'
    mixed.write_text('base-version\n')
    git('add', 'mixed.txt')
    git('commit', '-qm', 'Base commit')
    git('worktree', 'add', '--detach', str(linked))
    (linked / 'linked-only.txt').write_text('linked-only-content\n')
    mixed.write_text('staged-version\n')
    git('add', 'mixed.txt')
    mixed.write_text('first-worktree-version\n')
    (main / 'untracked.txt').write_text('untracked-content\n')

    fixture = root / 'catalog.json'
    session = json.loads(Path(__file__).parents[1].joinpath('sessions/catalog.json').read_text())['sessions'][0]
    session.update(cwd=str(main), archived=False)
    fixture.write_text(json.dumps({'sessions': [session]}))

    def open_changes(terminal):
        terminal.resize(40, 119)
        terminal.send(b'\x1b`')
        terminal.expect('Base commit')
        terminal.send(b'\x1b[1;3C')
        terminal.expect_focus('Git Worktrees')
        terminal.send(b'\x1b[Az')
        terminal.wait(lambda: 'Working changes' in terminal.line(0))

    def details_text(terminal):
        rows, cols = terminal.dimensions
        start = terminal.line(0, 0, cols).find('Working changes')
        if start < 0:
            return ''
        lines = (terminal.line(row, start, cols).strip('│┃ ') for row in range(1, rows - 1))
        return ' '.join(' '.join(lines).split())

    def expect_details(terminal, text):
        terminal.wait(lambda: text in details_text(terminal))

    terminal = Terminal([binary, 'browse', '--fixture', str(fixture), str(main)], env)
    try:
        open_changes(terminal)
        expect_details(terminal, 'Staged > mixed.txt Unstaged mixed.txt Untracked untracked.txt')
        terminal.send(b'\t\r')
        expect_details(terminal, '-base-version +staged-version')
        terminal.send(b'\x1b')
        expect_details(terminal, 'Staged > mixed.txt')
        terminal.send(b'\x1b[B\r')
        expect_details(terminal, '-staged-version +first-worktree-version')
        mixed.write_text('second-worktree-version\n')
        expect_details(terminal, '-staged-version +second-worktree-version')
        mixed.write_text('third-worktree-version\n')
        expect_details(terminal, '-staged-version +third-worktree-version')

        git('add', 'mixed.txt', 'untracked.txt')
        expect_details(terminal, 'Staged > mixed.txt untracked.txt')
        terminal.wait(lambda: 'Unstaged · mixed.txt' not in terminal.text())
        terminal.send(b'\r')
        expect_details(terminal, '-base-version +third-worktree-version')
        git('commit', '-qm', 'Clean commit')
        terminal.expect('Clean — no uncommitted changes')
        terminal.send(b'r')
        terminal.expect('Clean — no uncommitted changes')
        terminal.send(b'\t\x1b[B')
        terminal.expect('Commit information')
        terminal.expect('Clean commit')
        terminal.finish()
    finally:
        terminal.close()

    terminal = Terminal([binary, 'browse', '--fixture', str(fixture), str(linked)], env)
    try:
        open_changes(terminal)
        expect_details(terminal, 'Untracked > linked-only.txt')
        assert 'mixed.txt' not in terminal.text()
        terminal.text()
        rows, cols = terminal.dimensions
        row, col = next((row, line.index('linked-only.txt')) for row in range(rows)
                        if 'linked-only.txt' in (line := terminal.line(row, 0, cols)))
        terminal.send(f'\x1b[<0;{col + 1};{row + 1}M\x1b[<0;{col + 1};{row + 1}m'.encode())
        terminal.expect('+linked-only-content')
        terminal.finish()
    finally:
        terminal.close()
print('live working changes, staged and unstaged patches, clean transition, and checkout isolation: passed')
