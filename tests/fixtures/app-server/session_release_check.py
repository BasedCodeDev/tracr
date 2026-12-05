"""Single-session Stop and folder release through the Workspace and Activity panel."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from pty_support import Terminal, stop_terminal_host

binary = str(Path(sys.argv[1]).resolve())
fake = Path(__file__).with_name('release_fake.py').resolve()
active = {'type': 'active', 'activeFlags': []}


def settings(home, **changes):
    native = home / 'native.json'
    state = json.loads(native.read_text()) if native.exists() else {}
    state.update(changes)
    staging = native.with_suffix('.tmp')
    staging.write_text(json.dumps(state))
    staging.replace(native)


def fixture(root, cwd, title, **extra):
    home = root / title
    home.mkdir()
    settings(home, cwd=str(cwd), title=title, loaded=True, **extra)
    return home


def state(home):
    return json.loads((home / 'native.json').read_text())


def resumes(home):
    return sum(
        json.loads(line)['method'] == 'thread/resume'
        for line in (home / 'live_requests.jsonl').read_text().splitlines()
    )


def snapshots(homes):
    return {home: (home / 'sessions/fixture.jsonl').read_bytes() for home in homes}


def verify_conversations(saved, locations):
    assert snapshots(saved) == saved
    for home, cwd in locations.items():
        assert state(home)['cwd'] == str(cwd)
        assert cwd.is_dir()
        methods = {
            json.loads(line)['method'] for line in (home / 'requests.jsonl').read_text().splitlines()
        }
        assert methods <= {'initialize', 'thread/list', 'thread/read', 'thread/turns/list'}, methods


def scroll_pages(t, pages, title):
    def contents():
        t.text()
        rows, cols = t.dimensions
        lines = [''.join(t.cells.get((y, x), ' ') for x in range(cols)) for y in range(rows)]
        for y, line in enumerate(lines):
            left = line.find(f'╭ {title} ')
            right = line.find('╮', left + 1)
            if left >= 0 and right > left:
                body = []
                for row in lines[y + 1:]:
                    if row[left] != '│':
                        break
                    body.append(row[left + 1:right].strip())
                return ' '.join(body)
        return ''

    screenshots = [contents()]
    for _ in range(pages):
        t.send(b'\x1b[6~')
        deadline = time.monotonic() + 1
        t.wait(lambda: contents() != screenshots[-1] or time.monotonic() >= deadline)
        screen = contents()
        if screen == screenshots[-1]:
            break
        screenshots.append(screen)
    return ' '.join(screenshots)


def environment(root):
    env = os.environ.copy()
    env.pop('TRACR_DEV_CONTROL', None)
    return {
        **env,
        'HOME': str(root),
        'XDG_CONFIG_HOME': str(root / 'config'),
        'XDG_CACHE_HOME': str(root / 'cache'),
        'XDG_STATE_HOME': str(root / 'state'),
        'GIT_CEILING_DIRECTORIES': str(root),
        'GIT_CONFIG_GLOBAL': '/dev/null',
        'GIT_CONFIG_NOSYSTEM': '1',
    }


def terminal(root, cwd, homes):
    args = [binary, '--codex-bin', str(fake)]
    for home in homes:
        args.extend(['--codex-home', str(home)])
    return Terminal([*args, str(cwd)], environment(root))


def repo(root):
    project = root / 'project'
    project.mkdir()
    git(project, 'init', '-qb', 'main')
    # Keep the deferred project setup dialog out of the release key sequences.
    project_dir = project / '.aiproj'
    project_dir.mkdir()
    (project_dir / 'project').write_text('version = 1\n')
    git(project, 'add', '.aiproj/project')
    git(project, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
        'commit', '-qm', 'Idle release fixture')
    return project


def git(project, *args):
    subprocess.run(['git', '-C', str(project), *args], check=True, capture_output=True,
                   env=environment(project.parent))


with tempfile.TemporaryDirectory(prefix='tracr-picker-stop-') as tmp:
    root = Path(tmp)
    project = repo(root)
    homes = [fixture(root, project, f'Idle {name}', release_delay=.5)
             for name in ('alpha', 'beta', 'gamma')]
    state_dir = root / 'state' / 'tracr'
    state_dir.mkdir(parents=True)
    browser_state = state_dir / 'browser-state.json'
    browser_state.write_text(json.dumps({'folder': str(project)}))
    t = terminal(root, project, homes)
    try:
        t.inspect('ID: session')
        t.expect('Idle')
        saved = snapshots(homes)
        t.send(b'\x1b~')
        t.expect('Activity panel (3)')
        def visible_homes():
            return [item for row in t.activity_items() for item in homes if item.name in row]

        t.wait(lambda: len(visible_homes()) == len(homes))
        first, home, other = visible_homes()
        t.select_open_session(home.name)
        t.send(b'\x1b[3~')
        t.wait(lambda: any('Checking session activity' in row for row in t.activity_items()))
        t.wait(lambda: any('Releasing session' in row for row in t.activity_items()))
        t.wait(lambda: any(f'Stopped {home.name}' in row for row in t.activity_items()))
        t.expect('Activity panel (2)')
        t.wait(lambda: any('> ' in row and other.name in row for row in t.activity_items()))
        assert not state(home)['loaded'] and state(other)['loaded'] and state(first)['loaded']
        assert (state_dir / 'relocation.lock').is_file()
        assert browser_state.is_file()

        t.send(b'x')
        t.wait(lambda: any(f'Stopped {other.name}' in row for row in t.activity_items()))
        t.expect('Activity panel (1)')
        t.wait(lambda: any('> ' in row and first.name in row for row in t.activity_items()))
        t.send(b'U')
        t.wait(lambda: any(f'Stopped {first.name}' in row for row in t.activity_items()))
        t.expect('No open sessions')
        t.send(b'\x1b')
        t.wait(lambda: 'Activity panel (' not in t.text())
        t.workspace_tab('Search')
        t.expect('Unloaded')
        t.send(b'\x1b[3~')
        t.expect('This session is already stopped.')
        t.inspect('ID: session')
        assert all(not state(item)['loaded'] and resumes(item) == 1 for item in homes)
        verify_conversations(saved, {item: project for item in homes})
        t.finish()
    finally:
        t.close()


with tempfile.TemporaryDirectory(prefix='tracr-session-release-') as tmp:
    root = Path(tmp)
    project = repo(root)
    home = fixture(root, project, 'Selected idle conversation', release_delay=.5)
    t = terminal(root, project, [home])
    try:
        t.inspect('ID: session')
        t.expect('Idle')
        saved = snapshots([home])
        t.expect_action('Delete session…')
        t.workspace_tab('Git')
        t.expect('Idle · Selected idle conversation')
        t.expect('[HEAD] Idle release fixture')
        t.expect_focus('Git Worktrees')
        t.expect_action('Select worktree folder')
        t.send(b'\x1b[B')
        t.expect_action('Stop session')
        t.send(b'\x1b[3~')
        t.expect('Releasing session')
        t.expect('Stopped Selected idle conversation')
        t.expect_focus('Git Worktrees')
        t.workspace_tab('Search')
        t.expect('Unloaded')
        assert not state(home)['loaded'] and resumes(home) == 1
        verify_conversations(saved, {home: project})
        t.finish()
    finally:
        t.close()

with tempfile.TemporaryDirectory(prefix='tracr-folder-release-') as tmp:
    root = Path(tmp)
    project = repo(root)
    child = project / 'child'
    linked = root / 'linked'
    outside = root / 'unrelated'
    child.mkdir()
    outside.mkdir()
    git(project, 'worktree', 'add', '-qb', 'feature', str(linked))
    direct = fixture(root, project, 'Direct idle', attached=True)
    descendant = fixture(root, child, 'Child idle')
    worktree = fixture(root, linked, 'Linked idle', release_delay=.2)
    busy = fixture(root, child, 'Became active')
    terminals = fixture(root, child, 'Has background commands', terminals=True)
    archived = fixture(root, project, 'Hidden archived', archived=True)
    unrelated = fixture(root, outside, 'Outside scope')
    running = fixture(root, child, 'Already running', status=active, active_turn='batch-turn')
    wrong_home = fixture(root, child, 'Wrong server home', server_home=str(unrelated))
    changed = fixture(root, child, 'Stale metadata')
    side_chat = fixture(root, child, 'Side chat', attached_to='parent-session', attached=True)
    locations = {
        direct: project, descendant: child, worktree: linked, busy: child, terminals: child,
        archived: project, unrelated: outside, running: child, wrong_home: child, changed: child,
        side_chat: child,
    }
    t = terminal(root, project, locations)
    try:
        t.inspect('ID: session')
        t.send(b'\x1b1')
        t.expect_focus('Folders')
        t.expect('⑂ feature')
        saved = snapshots(locations)
        t.action('Stop sessions…')
        t.expect('Esc cancels')
        review = scroll_pages(t, 15, 'Stop sessions')
        for title in ('Linked idle', 'Child idle', 'Direct idle', 'Became active', 'Side chat'):
            assert title in review, review
        for title in ('Hidden archived', 'Outside scope'):
            assert title not in review, review
        assert all(resumes(home) == 0 for home in locations)
        settings(busy, status=active)
        settings(changed, updated_at=201)
        t.send(b'\t\r')
        t.expect('Stop results')
        t.resize(80, 220)
        report = scroll_pages(t, 20, 'Stop results')
        for outcome in (
            'This session is still loaded.', 'Active or live status could not be verified.',
            'Background commands are running.',
            'Session changed before release', 'This session is a side chat.',
        ):
            assert outcome in report, report
        assert 'Session no longer appears' not in report, report
        assert 'Stop listed sessions…' not in report, report
        assert 'turn batch-turn' in report, report
        assert state(running)['active_turn'] == 'batch-turn'
        assert resumes(direct) == resumes(descendant) == resumes(worktree) == 1
        blocked = (busy, terminals, archived, unrelated, running, wrong_home, changed)
        assert state(side_chat)['loaded']
        assert all(resumes(home) == 0 for home in blocked)
        assert resumes(side_chat) == 1
        assert not state(descendant)['loaded'] and not state(worktree)['loaded']
        assert all(state(home)['loaded'] for home in (direct, *blocked))
        verify_conversations(saved, locations)
        t.send(b'\r')
        t.wait(lambda: 'Stop results' not in t.text())
        t.finish()
    finally:
        t.close()

def check_managed_close(keep_side_loaded, individual=False, shared=True):
    with tempfile.TemporaryDirectory(prefix='tracr-close-release-') as tmp:
        root = Path(tmp)
        project = repo(root)
        home = fixture(root, project, 'Managed parent', managed=True, attached=True,
                       side_loaded=shared, keep_side_loaded=keep_side_loaded)
        t = terminal(root, project, [home])
        try:
            if shared:
                t.expect('Managed side chat')
                t.send(b'\x1b[H\x1b[B')
            t.expect('> Managed parent Idle')
            t.inspect('ID: session')
            t.send(b'\r')
            t.expect('DISPOSABLE IDLE CODEX TERMINAL')
            assert (home / 'terminal-started').exists()
            saved = snapshots([home])
            saved_side = (home / 'sessions/side-fixture.jsonl').read_bytes()
            if individual:
                t.send(b'\x02')
                t.expect_focus('Search')
                t.send(b'\x1b~')
                t.expect(f'Activity panel ({2 if shared else 1})')
                t.select_open_session('Managed parent')
                if shared:
                    settings(home, status=active, active_turn='protected-turn', terminals=True)
                t.action('Stop session')
                if shared:
                    t.wait(lambda: any('Managed side chat shares this terminal' in row
                                       for row in t.activity_items()))
                    assert state(home)['active_turn'] == 'protected-turn'
                    assert state(home)['terminals'] and state(home)['side_loaded']
                    assert state(home)['loaded'] and not (home / 'terminal-closed').exists()
                    methods = {json.loads(line)['method'] for line in
                               (home / 'live_requests.jsonl').read_text().splitlines()}
                    assert methods.isdisjoint({'turn/interrupt', 'thread/backgroundTerminals/terminate'})
                else:
                    t.wait(lambda: any('Stopped Managed parent' in row for row in t.activity_items()))
                    t.expect('No open sessions')
                    assert not state(home)['loaded'] and (home / 'terminal-closed').exists()
                verify_conversations(saved, {home: project})
                assert (home / 'sessions/side-fixture.jsonl').read_bytes() == saved_side
                t.send(b'\x1b')
                t.wait(lambda: 'Activity panel (' not in t.text())
                t.finish()
                return

            t.send(b'\x1b`')
            t.expect('╭ Workspace')
            t.send(b'\x1b1')
            t.expect_focus('Folders')

            def review_release():
                t.action('Stop sessions…')
                t.expect('>[ Cancel ]')
                t.send(b'\t\r')
                if not state(home).get('side_terminals'):
                    t.expect('Parent: Managed parent')
                label = ('Stop commands and sessions…' if state(home).get('side_terminals')
                         else 'Stop listed sessions…')
                t.expect(label)
                assert not (home / 'terminal-closed').exists()

            def review_close():
                t.send(b'\t\r')
                if state(home).get('side_terminals'):
                    t.expect('Stop the listed commands')
                    t.expect('Stop sleep 300')
                else:
                    t.expect('Stop the listed sessions?')
                t.expect('>[ Cancel ]')
                assert not (home / 'terminal-closed').exists()

            if not keep_side_loaded:
                review_release()
                review_close()
                t.send(b'\r')
                t.expect('Stop listed sessions…')
                assert not (home / 'terminal-closed').exists()
                review_close()
                settings(home, side_status=active)
                t.send(b'\t\r')
                t.expect('A dependent conversation is active')
                assert not (home / 'terminal-closed').exists()
                settings(home, side_status={'type': 'idle'})

                t.send(b'\r')
                t.wait(lambda: 'Stop results' not in t.text())
                review_release()
                review_close()
                settings(home, terminals=True)
                t.send(b'\t\r')
                t.expect('The parent session has background commands running.')
                assert not (home / 'terminal-closed').exists()
                settings(home, terminals=False)

                t.send(b'\r')
                t.wait(lambda: 'Stop results' not in t.text())
            if keep_side_loaded:
                settings(home, side_terminals=True)
            review_release()
            review_close()
            before = resumes(home)
            t.send(b'\t\r')
            t.expect('Tracr stopped its Codex client.')
            t.expect('Stopped.')
            if keep_side_loaded:
                t.expect('Reviewed background commands cleared.')
                t.expect('Side chat is still loaded.')
                assert not state(home)['side_terminals']
            else:
                t.expect('Side chat stopped with the parent session.')
            assert (home / 'terminal-closed').exists()
            assert resumes(home) == before + 1
            assert not state(home)['loaded'] and state(home)['side_loaded'] == keep_side_loaded
            verify_conversations(saved, {home: project})
            assert (home / 'sessions/side-fixture.jsonl').read_bytes() == saved_side
            t.send(b'\r')
            t.wait(lambda: 'Stop results' not in t.text())
            t.finish()
        finally:
            t.close()
            if individual and shared:
                # The refusal deliberately leaves this fixture’s terminal running.
                stop_terminal_host()


check_managed_close(False)
check_managed_close(True)
check_managed_close(False, individual=True)
check_managed_close(False, individual=True, shared=False)


def check_active_stop(command_remains):
    with tempfile.TemporaryDirectory(prefix='tracr-release-work-') as tmp:
        root = Path(tmp)
        project = repo(root)
        home = fixture(root, project, 'Active work', active_turn='active-turn',
                       status=active, terminals=True, interrupt_delay=.5, terminate_delay=.5,
                       terminate_mode='remains' if command_remains else 'success')
        t = terminal(root, project, [home])
        try:
            t.inspect('ID: session')
            saved = snapshots([home])
            t.action('Stop session')
            t.expect('Interrupting turn active-turn')
            t.expect('Stopping command sleep 300')
            if command_remains:
                t.expect('Turn interrupted. Could not verify that the command stopped.')
                assert state(home)['terminals'] and state(home)['loaded']
            else:
                t.expect('Stopped Active work')
                assert not state(home)['terminals'] and not state(home)['loaded']
            assert 'active_turn' not in state(home)
            verify_conversations(saved, {home: project})
            t.finish()
        finally:
            t.close()


check_active_stop(False)
check_active_stop(True)

def check_changed_work(turn_changed):
    with tempfile.TemporaryDirectory(prefix='tracr-release-change-') as tmp:
        root = Path(tmp)
        project = repo(root)
        home = fixture(root, project, 'Changed work', terminals=True)
        t = terminal(root, project, [home])
        try:
            t.inspect('ID: session')
            if turn_changed:
                settings(home, active_turn='original-turn', status=active, replace_turn='new-turn')
            else:
                replacement = dict(processId='p2', itemId='i2', command='sleep 400', cwd=str(project))
                settings(home, replace_terminals=[replacement])
            t.action('Stop session')
            if turn_changed:
                t.expect('The active turn changed.')
                assert state(home)['active_turn'] == 'new-turn'
            else:
                t.expect('The background command list changed.')
                assert state(home)['terminals'] == [replacement]
            methods = {json.loads(line)['method'] for line in
                       (home / 'live_requests.jsonl').read_text().splitlines()}
            assert methods.isdisjoint({'turn/interrupt', 'thread/backgroundTerminals/terminate'})
            assert state(home)['loaded']
            t.finish()
        finally:
            t.close()


check_changed_work(True)
check_changed_work(False)

print('Single-session Stop and folder release passed.')
