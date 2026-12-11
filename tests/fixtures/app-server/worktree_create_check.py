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

def open_worktree(terminal, expected='Starting commit:', menu=False, key=b'w'):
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
                terminal.send(key)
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
    config = home / 'config.toml'
    config.write_text('[keybindings]\n"worktree.create" = ["w", "F10"]\n')
    fixture_daemon(home)
    (home / 'fake.json').write_text(json.dumps({'read_cwd': str(project)}))
    t = Terminal([binary, '--config', str(config), '--codex-home', str(home), '--codex-bin', str(fake), str(project)], env, start_tab='Sessions')
    try:
        t.expect_focus('Sessions')
        t.resize(80, 119)  # Full-width graph keeps commit subjects visible.
        # Sessions Actions opens this form without changing the selected checkout.
        t.expect_focus('Sessions')
        open_worktree(t, menu=True)
        t.send(b'cancelled')
        t.send(b'\r\r')
        t.expect('>[ Create worktree ]')
        assert not (project / '.worktrees').exists()
        t.send(b'\x1b')
        t.wait(lambda: 'Create worktree' not in t.text())
        assert not (project / '.worktrees').exists()
        t.workspace_tab('Git')
        open_worktree(t, key=b'\x1b[21~')
        t.send(b'feature/from-folder\r\r')
        t.expect('>[ Create worktree ]')
        assert 'this repository will require Git' not in t.text()
        t.resize(22, 70)
        t.expect('>[ Create worktree ]')
        t.send(b'\r')
        t.expect('FAKE CODING SESSION')
        t.send(b'\x1b2')
        created = project / '.worktrees/feature/from-folder'
        assert json.loads((home / 'launch.json').read_text())['cwd'] == str(created)
        assert git(created, 'rev-parse', 'HEAD') == head
        assert git(project, 'status', '--porcelain') == ''
        assert not (project / '.gitignore').exists()
        # The new worktree belongs to the same workspace, and Git follows its HEAD.
        t.resize(60, 100)
        t.workspace_tab('Git')
        t.expect('Second creation commit')
        # The old commit text remains visible during navigation. Wait
        # for the destination's HEAD label before interacting with its history.
        t.expect('[HEAD]');t.expect('[⑂ feature/from-folder]')
        first_title = git(project, 'show', '-s', '--format=%s', first)
        for _ in range(6):
            t.send(b'\x1b[B')
            try:
                t.expect_selected_commit(first_title, timeout=.5)
                break
            except AssertionError:
                pass
        else:
            raise AssertionError('Could not navigate past branch rows to ' + first_title)
        open_worktree(t)
        t.expect(first[:8])
        t.send(b'from-history\r\r\r')
        history = project / '.worktrees/from-history'
        t.wait(lambda: history.exists() and json.loads((home / 'launch.json').read_text())['cwd'] == str(history))
        t.wait(lambda: not t.workspace_visible())
        t.send(b'\x1b3')
        t.workspace_tab('Git')
        assert json.loads((home / 'launch.json').read_text())['cwd'] == str(history)
        assert git(history, 'rev-parse', 'HEAD') == first
        assert not (created / '.worktrees').exists()
        # Wait for refreshed ownership before opening the next operation.
        t.expect('[HEAD]');t.expect('[⑂ from-history]')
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
    t = Terminal([binary, '--config', str(config), '--codex-home', str(home), '--codex-bin', str(fake), str(project)], old_env, start_tab='Sessions')
    try:
        t.expect_focus('Sessions')
        t.resize(80, 119)
        t.workspace_tab('Git')
        # The menu snapshots availability while Git discovery is still updating.
        # This case checks version gating; the retrying shortcut waits for ownership.
        t.expect_focus('Git Worktrees');open_worktree(t, expected='requires Git 2.48 or newer', key=b'\x1b[21~')
        t.send(b'\x1b')
        t.wait(lambda: 'Create worktree' not in t.text())
        t.finish()
    finally:
        t.close()
print('Worktree creation: Sessions menu, selected commit, local excludes, cancellation, narrow layout and collision passed')
