"""Standalone idle release through Sessions, Folders, and Git."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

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
        assert methods <= {'initialize', 'thread/list', 'thread/read'}, methods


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
    git(project, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
        'commit', '--allow-empty', '-qm', 'Idle release fixture')
    return project


def git(project, *args):
    subprocess.run(['git', '-C', str(project), *args], check=True, capture_output=True,
                   env=environment(project.parent))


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
        t.action('Release idle session…')
        t.expect('>[ Cancel ]')
        t.send(b'\r')
        t.wait(lambda: 'Release these idle Codex sessions?' not in t.text())
        assert resumes(home) == 0

        t.send(b'\x1b`')
        t.expect('Idle Selected idle conversation')
        t.send(b'\x1b[1;3C')
        t.expect_action('Select worktree folder')
        t.send(b'\x1b[B')
        t.expect_action('Release idle session…')
        t.send(b'U')
        t.expect('>[ Cancel ]')
        t.expect('Codex home')
        t.expect('Selected idle conversation')
        assert resumes(home) == 0
        t.send(b'\t\r')
        t.expect('Releasing idle sessions…')
        t.expect('Idle release results')
        t.expect('Released.')
        t.send(b'\r')
        t.wait(lambda: 'Idle release results' not in t.text())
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
    running = fixture(root, child, 'Already running', status=active)
    wrong_home = fixture(root, child, 'Wrong server home', server_home=str(unrelated))
    changed = fixture(root, child, 'Stale metadata')
    side_chat = fixture(root, child, 'Side chat', attached_to='parent-session')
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
        t.action('Release idle sessions…')
        t.expect('Esc cancels')
        review = t.text()
        t.send(b'\x1b[6~')
        t.expect('Has background commands')
        review += t.text()
        t.send(b'\x1b[6~')
        t.expect('Linked idle')
        review += t.text()
        t.send(b'\x1b[F')
        t.expect('Wrong server home')
        review += t.text()
        for title in ('Linked idle', 'Child idle', 'Direct idle', 'Became active', 'Side chat'):
            assert title in review, review
        for title in ('Hidden archived', 'Outside scope', 'Already running'):
            assert title not in review, review
        assert all(resumes(home) == 0 for home in locations)
        settings(busy, status=active)
        settings(changed, updated_at=201)
        t.send(b'\t\r')
        t.expect('Idle release results')
        t.expect('Active or live status could not be verified.')
        report = t.text()
        t.send(b'\x1b[6~')
        t.wait(lambda: 'Active or live status could not be verified.' not in t.text())
        report += t.text()
        t.send(b'\x1b[F')
        t.expect('Shared daemon belongs to a different Codex home')
        report += t.text()
        for outcome in (
            'Still loaded in Codex.', 'Active or live status could not be verified.',
            'Background commands are running.', 'Shared daemon belongs to a different Codex home',
            'Session changed before release', 'This session is a side chat.',
        ):
            assert outcome in report, report
        assert 'Session no longer appears' not in report, report
        assert resumes(direct) == resumes(descendant) == resumes(worktree) == 1
        blocked = (busy, terminals, archived, unrelated, running, wrong_home, changed, side_chat)
        assert all(resumes(home) == 0 for home in blocked)
        assert not state(descendant)['loaded'] and not state(worktree)['loaded']
        assert all(state(home)['loaded'] for home in (direct, *blocked))
        verify_conversations(saved, locations)
        t.send(b'\r')
        t.wait(lambda: 'Idle release results' not in t.text())
        t.finish()
    finally:
        t.close()

print('Standalone idle release selection, confirmation, and mixed outcomes passed.')
