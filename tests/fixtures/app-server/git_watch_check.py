"""Native notifications update the UI without refresh and stay quiet when idle."""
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
real_git = shutil.which('git')
with tempfile.TemporaryDirectory(prefix='tracr-watch-') as directory:
    root = Path(directory)
    project = root/'project'; project.mkdir()
    env = {**os.environ, 'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1'}
    def git(*args):
        return subprocess.run([real_git, '-C', str(project), *args], env=env, check=True, capture_output=True).stdout.decode().strip()
    def commit(message):
        git('-c', 'user.name=Test', '-c', 'user.email=t@example.invalid', 'commit', '--allow-empty', '-qm', message)
    git('init', '-qb', 'main'); commit('Watch initial'); commit('Watch second')
    other = root/'other'; other.mkdir()
    git('-C', str(other), 'init', '-qb', 'main')
    git('-C', str(other), '-c', 'user.name=Test', '-c', 'user.email=t@example.invalid', 'commit', '--allow-empty', '-qm', 'Other initial')
    fixture = root/'catalog.json'
    base = json.loads(Path(__file__).parents[1].joinpath('sessions/catalog.json').read_text())['sessions'][0]
    base.update(cwd=str(project), archived=False)
    other_session = json.loads(json.dumps(base))
    other_session['key']['native_id'] = 'other'
    other_session.update(cwd=str(other), title='Other project session')
    fixture.write_text(json.dumps({'sessions': [base, other_session]}))
    bindir = root/'bin'; bindir.mkdir(); calls = root/'calls'
    wrapper = bindir/'git'
    wrapper.write_text('''#!/usr/bin/env python3
import os,sys
with open(os.environ['WATCH_CALLS'],'a') as f: f.write(' '.join(sys.argv[1:])+'\\n')
os.execv(os.environ['WATCH_GIT'], [os.environ['WATCH_GIT'], *sys.argv[1:]])
''')
    wrapper.chmod(0o755)
    env.update(PATH=str(bindir)+os.pathsep+env['PATH'], WATCH_CALLS=str(calls), WATCH_GIT=real_git)
    # Do not include the source checkout in this fixture's repository discovery.
    os.chdir(root)
    t = Terminal([binary, '--fixture', str(fixture), str(project)], env)
    def settle(seconds=1):
        end = time.monotonic()+seconds
        t.wait(lambda: time.monotonic() >= end, timeout=seconds+5)
    # The enclosing source checkout can receive unrelated notifications from
    # other tests. Count only Git reads for repositories owned by this fixture.
    def read_calls():
        return [line for line in calls.read_text().splitlines()
                if str(root) + os.sep in line and ' status ' not in ' '+line+' ']
    try:
        t.expect('Search')
        t.workspace_tab('Git')
        commit('Watch beside Sessions'); t.expect('Watch beside Sessions')
        t.resize(80, 119)  # The graph still refreshes at a narrower menu width.
        t.expect('Watch second'); t.expect('[HEAD]'); settle()
        commit('Watch external'); t.expect('Watch external'); t.expect('[HEAD]')
        git('tag', 'watch-tag'); t.expect('tag: watch-tag')
        git('branch', 'watch-branch'); t.expect('[watch-branch]')
        git('pack-refs', '--all'); settle()
        assert '[watch-branch]' in t.text()
        # Manual navigation must survive an external commit.
        selected_oid = git('rev-parse', '--short=7', 'HEAD~1')
        selected_title = git('show', '-s', '--format=%s', selected_oid)
        for _ in range(12):
            t.send(b'\x1b[B')
            try:
                t.expect_selected_commit(selected_title, timeout=.5)
                break
            except AssertionError:
                pass
        else:
            raise AssertionError('Could not navigate past branch rows to ' + selected_title)
        t.expect_action('Focus commit details')
        commit('Watch manual preserved'); t.expect('Watch manual preserved'); t.expect_action('Focus commit details')
        t.expect_selected_commit(git('show', '-s', '--format=%s', selected_oid))
        t.send(b'f'); t.expect('[HEAD]')
        git('checkout', '--detach', '-q'); settle(); t.expect('[HEAD]')
        git('checkout', '-q', 'main'); t.expect('[HEAD]')
        t.workspace_tab('Search'); settle()
        mark = len(read_calls())
        linked = root/'elsewhere'
        git('worktree', 'add', '-qb', 'watch-linked', str(linked))
        settle()
        assert not any(' log ' in ' '+line+' ' for line in read_calls()[mark:]), read_calls()[mark:]
        git('worktree', 'remove', str(linked)); settle()
        commit('Watch hidden commit'); settle()
        t.workspace_tab('Git'); t.expect('Watch hidden commit'); settle()
        mark = len(read_calls()); before = len(t.output)
        (project/'ordinary.txt').write_text('Source change is not metadata\n')
        t.expect('[⑃ main *]'); settle()
        # Status may consult Git's ignore rules for the ordinary edit. It must
        # not load history, and the subsequent idle interval must stay quiet.
        assert all(' check-ignore ' in line for line in read_calls()[mark:]), read_calls()[mark:]
        mark = len(read_calls()); before = len(t.output)
        git('status', '--porcelain'); git('log', '-1')
        git('-C', str(other), 'branch', 'inactive-change'); settle(2)
        assert len(read_calls()) == mark, read_calls()[mark:]
        assert len(t.output) == before, 'Unexpected unchanged-screen output'
        t.workspace_tab('Projects')
        t.send(b'other')
        t.expect('Filter: other')
        t.expect(f'{root.name}/other')
        assert 'Other initial' not in t.text()
        t.confirm_workspace()
        t.workspace_tab('Git')
        t.expect('Other initial')
        settle()
        mark = len(read_calls()); before = len(t.output)
        commit('Inactive old repository'); settle(1)
        assert len(read_calls()) == mark, read_calls()[mark:]
        assert len(t.output) == before, 'Old repository still wakes UI'
        git('-C', str(other), 'tag', 'active-other-tag'); t.expect('tag: active-other-tag')
        # Keep "other" selected while the project checkout changes under Projects.
        t.workspace_tab('Projects')
        t.expect('⑃ project')
        git('switch', '-qc', 'topic')
        t.expect('⑂ project')
        main_tree = root / 'main-checkout'
        git('worktree', 'add', str(main_tree), 'main')
        commit('Topic change')
        git('-C', str(main_tree), '-c', 'user.name=Test', '-c', 'user.email=t@example.invalid',
            'merge', '--no-ff', '-qm', 'Integrate topic', 'topic')
        t.expect('⑃ project')
        commit('New topic change')
        t.expect('⑂ project')
        # Quit releases the native inotify descriptor as well as Git children.
        t.finish()
    finally: t.close()
print('Native Git watch: external updates, manual mode, hidden history, registration changes and idle passed')
