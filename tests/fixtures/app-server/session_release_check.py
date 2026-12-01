"""Standalone idle release through Open sessions, Sessions, Folders, and Git."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from pty_support import Terminal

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


def scroll_pages(t, pages):
    screenshots = [t.text()]
    for _ in range(pages):
        t.send(b'\x1b[6~')
        settle = time.monotonic() + .12
        t.wait(lambda: time.monotonic() >= settle)
        screenshots.append(t.text())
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
    home = fixture(root, project, 'Picker idle conversation')
    state_dir = root / 'state' / 'tracr'
    state_dir.mkdir(parents=True)
    browser_state = state_dir / 'browser-state.json'
    browser_state.write_text(json.dumps({'folder': str(project)}))
    t = terminal(root, project, [home])
    try:
        t.inspect('ID: session')
        t.expect('Idle')
        saved = snapshots([home])
        t.send(b'O')
        t.expect('Open sessions (1)')
        t.inspect('ID: session')
        t.expect('Open sessions (1)')
        t.send(b'\x1b[3~')
        t.expect('Stop the selected Codex sessions?')
        t.send(b'\t\r')
        t.wait(lambda: 'Stop results' in t.text() or 'Could not stop session' in t.text())
        assert 'Stopped.' in t.text(), t.text()
        assert (state_dir / 'relocation.lock').is_file()
        assert browser_state.is_file()
        t.send(b'\r')
        t.wait(lambda: 'Stop results' not in t.text())
        t.expect('No open sessions')
        t.send(b'\x1b')
        t.wait(lambda: 'Open sessions' not in t.text())
        t.expect('Unloaded')
        t.send(b'\x1b[3~')
        t.expect('This session is already stopped.')
        t.inspect('ID: session')
        assert not state(home)['loaded'] and resumes(home) == 1
        verify_conversations(saved, {home: project})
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
        t.action('Stop session…')
        t.expect('>[ Cancel ]')
        t.send(b'\r')
        t.wait(lambda: 'Stop the selected Codex sessions?' not in t.text())
        assert resumes(home) == 0

        t.send(b'\x1b`')
        t.expect('Idle · Selected idle conversation')
        t.expect('[HEAD] Idle release fixture')
        t.send(b'\x1b[1;3C')
        t.expect_focus('Git Worktrees')
        t.expect_action('Select worktree folder')
        t.send(b'\x1b[B')
        t.expect_action('Stop session…')
        t.send(b'\x1b[3~')
        t.expect('>[ Cancel ]')
        t.expect('Codex home')
        t.expect('Selected idle conversation')
        assert resumes(home) == 0
        t.send(b'\t\r')
        t.expect('Checking session activity…')
        t.expect('Stop results')
        t.expect('Stopped.')
        t.send(b'\r')
        t.wait(lambda: 'Stop results' not in t.text())
        t.send(b'\x1b')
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
        t.send(b'\x1b`')
        t.send(b'\x1b[1;3D')
        t.expect_focus('Folders')
        t.expect('◇ feature')
        saved = snapshots(locations)
        t.action('Stop sessions…')
        t.expect('Esc cancels')
        review = scroll_pages(t, 5)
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
        report = scroll_pages(t, 7)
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

def check_managed_close(keep_side_loaded, individual=False):
    with tempfile.TemporaryDirectory(prefix='tracr-close-release-') as tmp:
        root = Path(tmp)
        project = repo(root)
        home = fixture(root, project, 'Managed parent', managed=True, attached=True,
                       side_loaded=True, keep_side_loaded=keep_side_loaded)
        t = terminal(root, project, [home])
        try:
            t.expect('Managed side chat')
            t.send(b'\x1b[H\x1b[B')
            t.expect('> Managed parent Idle')
            t.inspect('ID: session')
            t.send(b'\r')
            t.expect('DISPOSABLE IDLE CODEX TERMINAL')
            assert (home / 'terminal-started').exists()
            if individual:
                t.send(b'\x02')
                t.expect('Managed side chat')
            else:
                t.send(b'\x1b`')
                t.send(b'\x1b[1;3D')
                t.expect_focus('Folders')
            saved = snapshots([home])
            saved_side = (home / 'sessions/side-fixture.jsonl').read_bytes()

            def review_release():
                if individual:
                    t.send(b'\x1b[H')
                    t.action('Stop session…')
                else:
                    t.action('Stop sessions…')
                t.expect('>[ Cancel ]')
                t.send(b'\t\r')
                if not state(home).get('side_terminals'):
                    t.expect('Parent: Managed parent')
                if individual:
                    t.expect('Review parent and affected chats…')
                    t.send(b'\t\r')
                    t.expect('Include the parent session')
                    t.expect('Managed parent')
                    t.send(b'\t\r')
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

            if not keep_side_loaded and not individual:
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
check_managed_close(False, individual=True)

with tempfile.TemporaryDirectory(prefix='tracr-release-work-') as tmp:
    root = Path(tmp)
    project = repo(root)
    home = fixture(root, project, 'Reviewed work', active_turn='turn-reviewed',
                   status={'type': 'active', 'activeFlags': ['waitingOnApproval']}, terminals=True)
    t = terminal(root, project, [home])
    try:
        t.inspect('ID: session')
        saved = snapshots([home])

        def review_turn(turn_id):
            t.action('Stop session…')
            t.expect('>[ Cancel ]')
            t.send(b'\t\r')
            t.expect('Interrupt listed turns and retry…')
            t.send(b'\t\r')
            t.expect(f'turn {turn_id}')
            t.expect('>[ Cancel ]')

        review_turn('turn-reviewed')
        t.send(b'\r')
        t.expect('Stop results')
        assert state(home)['active_turn'] == 'turn-reviewed'
        t.send(b'\t\r')
        t.expect('Interrupt the listed Codex turns?')
        settings(home, active_turn='turn-replacement')
        t.send(b'\t\r')
        t.expect('The active turn changed.')
        assert state(home)['active_turn'] == 'turn-replacement'
        t.send(b'\r')
        t.wait(lambda: 'Stop results' not in t.text())

        review_turn('turn-replacement')
        t.send(b'\t\r')
        t.expect('Turn interrupted.')
        t.expect('Stop listed commands and retry…')
        assert 'active_turn' not in state(home)
        t.send(b'\t\r')
        t.expect('Stop sleep 300')
        t.expect('>[ Cancel ]')
        settings(home, terminals=[{'processId': 'p2', 'itemId': 'i2', 'command': 'sleep 400', 'cwd': str(project)}])
        t.send(b'\t\r')
        t.expect('background command list changed.')
        assert state(home)['terminals'][0]['processId'] == 'p2'
        t.send(b'\r')
        t.wait(lambda: 'Stop results' not in t.text())
        t.action('Stop session…')
        t.expect('>[ Cancel ]')
        t.send(b'\t\r')
        t.expect('Stop listed commands and retry…')
        t.send(b'\t\r')
        t.expect('Stop sleep 400')
        t.send(b'\t\r')
        t.expect('Reviewed background commands cleared.')
        assert not state(home)['terminals'] and not state(home)['loaded']
        verify_conversations(saved, {home: project})
        t.send(b'\r')
        t.wait(lambda: 'Stop results' not in t.text())
        t.finish()
    finally:
        t.close()

print('Standalone idle release selection, confirmation, and mixed outcomes passed.')
