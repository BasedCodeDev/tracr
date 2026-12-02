"""Worktree creation through both UI contexts; all repositories and sessions are disposable."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
from pty_support import Terminal, fixture_daemon

binary = str(Path(sys.argv[1]).resolve())
def select_git(terminal):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        terminal.expect('Folders Git Sessions')
        lines = [''.join(terminal.cells.get((y, x), ' ') for x in range(terminal.dimensions[1]))
                 for y in range(terminal.dimensions[0])]
        for y, line in enumerate(lines):
            if 'Folders' in line and 'Sessions' in line and ' Git ' in line:
                col = line.index(' Git ') + 2
                terminal.send(f'\x1b[<0;{col};{y+1}M\x1b[<0;{col};{y+1}m'.encode())
                break
        try:
            terminal.wait(lambda: '┏Git' in terminal.text(), timeout=.5)
            return
        except AssertionError:
            pass
    raise AssertionError(terminal.text())

def open_worktree(terminal, expected='Starting commit:', menu=False):
    # Discovery can invalidate ownership between a rendered shortcut and a key.
    # Retry only opening this non-mutating form; never retry creation.
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        try:
            if menu:
                terminal.send(b'?')
                terminal.expect('Search:')
                terminal.send(b'Create worktree')
                terminal.wait(lambda: terminal.text().count('Create worktree') >= 2,
                              timeout=.5)
                terminal.send(b'\r')
            else:
                terminal.send(b'w')
            terminal.wait(lambda: expected in terminal.text(), timeout=.5)
            return
        except AssertionError:
            screen = terminal.text()
            if 'Actions & shortcuts' in screen:
                terminal.send(b'?')
                terminal.wait(lambda: 'Actions & shortcuts' not in terminal.text())
            elif '╭ Create worktree' in screen:
                terminal.expect(expected)
                return
            elif 'Worktree information' in screen:
                raise AssertionError('Worktree action unexpectedly opened information')
    raise AssertionError(terminal.text()[-3000:])


with tempfile.TemporaryDirectory(prefix='tracr-create-worktree-') as directory:
    home = Path(directory)
    project = home / 'project'
    project.mkdir()
    env = {**os.environ, 'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1'}
    def git(path, *args):
        return subprocess.check_output(['git', '-C', str(path), *args], env=env, stderr=subprocess.PIPE).decode().strip()
    git(project, 'init', '-q')
    git(project, '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', 'commit', '--allow-empty', '-qm', 'First creation commit')
    first = git(project, 'rev-parse', 'HEAD')
    git(project, '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', 'commit', '--allow-empty', '-qm', 'Second creation commit')
    head = git(project, 'rev-parse', 'HEAD')
    fake = home / 'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)
    fixture_daemon(home)
    (home / 'fake.json').write_text(json.dumps({'read_cwd': str(project)}))
    t = Terminal([binary, '--codex-home', str(home), '--codex-bin', str(fake), str(project)], env, start_in_sessions=False)
    try:
        t.expect('Sessions')
        t.resize(80, 119)  # Full-width graph keeps commit subjects visible.
        t.expect_focus('Folders')
        # Folders menu and keyboard use the same action; escape before execution is inert.
        t.expect_focus('Folders')
        open_worktree(t, menu=True)
        t.send(b'cancelled')
        t.send(b'\r\r')
        t.expect('>[ Create worktree ]')
        assert not (project / '.worktrees').exists()
        t.send(b'\x1b')
        t.wait(lambda: 'Create worktree' not in t.text())
        assert not (project / '.worktrees').exists()
        open_worktree(t)
        t.send(b'feature/from-folder\r\r')
        t.expect('>[ Create worktree ]')
        assert 'this repository will require Git' not in t.text()
        t.resize(22, 70)
        t.expect('>[ Create worktree ]')
        t.send(b'\r')
        t.expect('FAKE CODING SESSION')
        t.send(b'\x1b`')
        created = project / '.worktrees/feature/from-folder'
        assert json.loads((home / 'launch.json').read_text())['cwd'] == str(created)
        assert git(created, 'rev-parse', 'HEAD') == head
        assert git(project, 'status', '--porcelain') == ''
        assert not (project / '.gitignore').exists()
        # New worktree is selected in Folders, and its HEAD is followed.
        t.resize(60, 100)
        t.expect_focus('Folders')
        select_git(t)
        t.expect('Second creation commit')
        # The old commit text remains visible during navigation. Wait
        # for the destination's HEAD label before interacting with its history.
        t.expect('[HEAD]');t.expect('[◇ feature/from-folder]')
        t.send(b'\x1b[B')
        t.expect_selected_commit(git(project, 'show', '-s', '--format=%s', first))
        open_worktree(t)
        t.expect(first[:8])
        t.send(b'from-history\r\r\r')
        history = project / '.worktrees/from-history'
        t.wait(lambda: history.exists() and json.loads((home / 'launch.json').read_text())['cwd'] == str(history))
        t.wait(lambda: '╭ Workspace' not in t.text())
        t.send(b'\x1b`')
        select_git(t)
        assert json.loads((home / 'launch.json').read_text())['cwd'] == str(history)
        assert git(history, 'rev-parse', 'HEAD') == first
        assert not (created / '.worktrees').exists()
        # Wait for refreshed ownership before opening the next operation.
        t.expect('[HEAD]');t.expect('[◇ from-history]')
        # Existing branch rejection retains the editable input.
        open_worktree(t, menu=True)
        t.send(b'from-history\r\r\r')
        t.expect('That branch already exists')
        t.expect('from-history')
        t.send(b'\x1b')
        t.wait(lambda: 'Create worktree' not in t.text())
        t.finish()
    finally:
        t.close()
    # Feature gating is checked against the invoked Git, independently of browsing.
    real_git = shutil.which('git')
    bindir = home / 'bin'
    bindir.mkdir()
    wrapper = bindir / 'git'
    wrapper.write_text('#!/usr/bin/env python3\nimport os, sys\nif "--version" in sys.argv:\n print("git version 2.47.0")\nelse:\n os.execv(' + repr(real_git) + ', [' + repr(real_git) + '] + sys.argv[1:])\n')
    wrapper.chmod(0o755)
    old_env = {**env, 'PATH': str(bindir) + os.pathsep + env['PATH']}
    t = Terminal([binary, '--codex-home', str(home), '--codex-bin', str(fake), str(project)], old_env, start_in_sessions=False)
    try:
        t.expect('Sessions')
        t.resize(80, 119)
        t.expect_focus('Folders')
        # The menu snapshots availability while Git discovery is still updating.
        # This case checks version gating; the retrying shortcut waits for ownership.
        t.expect_focus('Folders');open_worktree(t, expected='requires Git 2.48 or newer')
        t.send(b'\x1b')
        t.wait(lambda: 'Create worktree' not in t.text())
        t.finish()
    finally:
        t.close()
print('Worktree creation: Folders/menu, selected commit, local excludes, cancellation, narrow layout and collision passed')
