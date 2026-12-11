"""Single-session Stop and folder release through the Workspace and Activity panel."""
import json
from pathlib import Path
import tempfile

from release_support import (active, expect_stop_row, expect_workspace_message, fixture, git, repo, resumes,
                             scroll_pages, settings, snapshots, state, terminal, verify_conversations)


with tempfile.TemporaryDirectory(prefix='tracr-picker-stop-') as tmp:
    root = Path(tmp)
    project = root / 'project'
    project.mkdir()
    homes = [fixture(root, project, f'Idle {name}', release_delay=1)
             for name in ('alpha', 'beta', 'gamma', 'delta')]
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
        t.expect('Activity panel (4)')
        def visible_homes():
            return [item for row in t.activity_items() for item in homes if item.name in row]

        t.wait(lambda: len(visible_homes()) == len(homes))
        top, first, home, other = visible_homes()
        t.select_open_session(home.name)
        t.send(b'\x1b[3~')
        expect_stop_row(t, home.name, 'Checking session activity', activity=True)
        expect_stop_row(t, home.name, 'Releasing', activity=True)
        t.send(b'\x1b[A')
        t.wait(lambda: any('> ' in row and first.name in row for row in t.activity_items()))
        expect_stop_row(t, home.name, 'Releasing', activity=True)
        expect_stop_row(t, home.name, 'Stopped', activity=True)
        t.expect('Activity panel (3)')
        t.wait(lambda: any('> ' in row and first.name in row for row in t.activity_items()))
        assert not state(home)['loaded'] and state(other)['loaded'] and state(first)['loaded']
        assert (state_dir / 'relocation.lock').is_file()
        assert browser_state.is_file()

        # Select the retained result again. When it disappears the cursor goes
        # to its immediate predecessor, which is neither the top nor the next row.
        t.select_open_session(home.name)
        t.wait(lambda: not any(home.name in row for row in t.activity_items()))
        t.wait(lambda: any('> ' in row and first.name in row for row in t.activity_items()))
        t.send(b'x')
        expect_stop_row(t, first.name, 'Stopped', activity=True)
        t.expect('Activity panel (2)')
        t.wait(lambda: any('> ' in row and top.name in row for row in t.activity_items()))
        t.send(b'x')
        expect_stop_row(t, top.name, 'Stopped', activity=True)
        t.wait(lambda: any('> ' in row and other.name in row for row in t.activity_items()))
        t.send(b'U')
        expect_stop_row(t, other.name, 'Stopped', activity=True)
        t.expect('No open sessions')
        t.send(b'\x1b')
        t.wait(lambda: 'Activity panel (' not in t.text())
        t.send(b'\x1b2')
        t.expect_focus('Sessions')
        t.expect('Unloaded')
        t.send(b'\x1b[B\x1b[3~')
        expect_workspace_message(t, 'This session is already stopped.')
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
        t.wait(lambda: any('> ' in t.line(row) and '[⑃ main]' in t.line(row)
                           for row in range(t.dimensions[0])))
        t.send(b'\x1b[B')
        t.wait(lambda: any('> ' in t.line(row) and 'Selected idle conversation' in t.line(row)
                           for row in range(t.dimensions[0])))
        t.expect_action('Stop session')
        t.send(b'\x1b[3~')
        expect_stop_row(t, home.name, 'Releasing')
        expect_stop_row(t, home.name, 'Stopped')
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
        t.expect_focus('Sessions')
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

def check_managed_close(keep_side_loaded):
    with tempfile.TemporaryDirectory(prefix='tracr-close-release-') as tmp:
        root = Path(tmp)
        project = repo(root)
        home = fixture(root, project, 'Managed parent', managed=True, attached=True,
                       side_loaded=True, keep_side_loaded=keep_side_loaded)
        t = terminal(root, project, [home])
        try:
            t.expect('Managed side chat')
            t.send(b'Managed parent')
            t.wait(lambda: 'Managed side chat' not in t.text())
            t.inspect('ID: session')
            t.send(b'\r')
            t.expect('DISPOSABLE IDLE CODEX TERMINAL')
            saved = snapshots([home])
            saved_side = (home / 'sessions/side-fixture.jsonl').read_bytes()
            t.send(b'\x1b2')
            t.wait(t.workspace_visible)
            t.workspace_tab('Sessions')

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


check_managed_close(False)
check_managed_close(True)


def check_active_stop(command_remains):
    with tempfile.TemporaryDirectory(prefix='tracr-release-work-') as tmp:
        root = Path(tmp)
        project = repo(root)
        home = fixture(root, project, 'Active work', active_turn='active-turn',
                       status=active, terminals=True, interrupt_delay=1, terminate_delay=1,
                       terminate_mode='remains' if command_remains else 'success')
        t = terminal(root, project, [home])
        try:
            t.inspect('ID: session')
            saved = snapshots([home])
            t.action('Stop session')
            expect_stop_row(t, home.name, 'Interrupting turn active-turn')
            expect_stop_row(t, home.name, 'Stopping command sleep 300')
            if command_remains:
                expect_stop_row(t, home.name, 'Turn interrupted')
                expect_workspace_message(t, 'Could not verify that the command stopped.')
                assert state(home)['terminals'] and state(home)['loaded']
            else:
                expect_stop_row(t, home.name, 'Stopped')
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
                expect_stop_row(t, home.name, 'The active turn changed.')
                assert state(home)['active_turn'] == 'new-turn'
            else:
                expect_stop_row(t, home.name, 'The background command list changed.')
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
