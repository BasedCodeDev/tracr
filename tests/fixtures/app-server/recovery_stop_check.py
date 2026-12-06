"""Stop recovery through the UI with a real process holding a Codex writer flock."""
import fcntl
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from pty_support import stop_terminal_host
from release_support import (environment, expect_stop_row, fake, fixture, repo, settings,
                             snapshots, state, terminal, verify_conversations)


SESSION = '01a20206-cc1c-7902-b7de-aaaaa1234567'
GUARDIAN = '01a20206-cc1c-7902-b7de-bbbbb1234567'
DELETE = b'\x1b[3~'
ACTIVITY = b'\x1b~'
CASES = ('stale', 'managed', 'managed-after-release', 'external', 'different-holder')


def provider_released(home):
    requests = [json.loads(line) for line in (home / 'live_requests.jsonl').read_text().splitlines()]
    return any(r['method'] == 'thread/unsubscribe' and r['params']['threadId'] == SESSION
               for r in requests)


def writer_held(home, tid):
    with (home / 'thread-writer-locks' / (tid + '.lock')).open('r') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        return False


def check(case):
    managed_writer = case in ('managed', 'managed-after-release')
    with tempfile.TemporaryDirectory(prefix='stop-') as tmp:
        root = Path(tmp)
        project = repo(root)
        home = fixture(root, project, 'Recovery chat', session_id=SESSION,
                       managed=case != 'stale', attached=False)
        rollout = home / 'sessions' / f'rollout-2026-12-07T00-00-00-{SESSION}.jsonl'
        rollout.parent.mkdir()
        contents = '\n'.join(json.dumps({'type': kind, 'payload': data}) for kind, data in [
            ('session_meta', {'id': SESSION, 'cwd': str(project)}),
            ('event_msg', {'type': 'user_message', 'message': 'Keep this conversation'}),
            ('event_msg', {'type': 'task_complete'}),
        ]) + '\n'
        rollout.write_text(contents)
        rollouts = {SESSION: str(rollout)}
        if managed_writer:
            guardian = rollout.with_name(rollout.name.replace(SESSION, GUARDIAN))
            guardian.write_text(json.dumps({
                'type': 'session_meta',
                'payload': {'id': GUARDIAN, 'source': {'subAgent': {'other': 'guardian'}}},
            }) + '\n')
            rollouts[GUARDIAN] = str(guardian)
        settings(home, writer_rollouts=rollouts)
        external = None
        t = terminal(root, project, [home])
        try:
            t.inspect('ID: ' + SESSION)
            saved = snapshots([home])
            if managed_writer or case == 'different-holder':
                if case == 'different-holder':
                    settings(home, writer_rollouts={})
                t.send(b'\r')
                t.expect('DISPOSABLE IDLE CODEX TERMINAL')
                managed_pid = int((home / 'terminal-started').read_text())
            if case in ('external', 'different-holder'):
                settings(home, writer_rollouts=rollouts)
                external = subprocess.Popen(
                    [str(fake), 'resume', SESSION], cwd=project,
                    env={**environment(root), 'CODEX_HOME': str(home)},
                    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
            if case != 'stale':
                t.wait((home / 'writer.pid').exists)
                pid = int((home / 'writer.pid').read_text())
                assert all(writer_held(home, tid) for tid in rollouts)
            if case == 'managed':
                settings(home, loaded=False)
            if case == 'external':
                t.action('Stop session')
            else:
                t.send(ACTIVITY)
                t.select_open_session(home.name)
                if managed_writer:
                    t.send(b'i')
                    t.expect('Session information')
                    t.expect('Managed terminal attached')
                    t.send(b'i')
                    t.wait(lambda: 'Session information' not in t.text())
                if case == 'stale':
                    # The provider unloads between selection and Stop's inventory.
                    settings(home, unload_before_stop=True)
                t.send(DELETE)
            if external is not None:
                expect_stop_row(t, home.name, 'External holder', activity=case == 'different-holder')
                if case == 'external':
                    t.inspect(f'PID {pid}')
                    assert provider_released(home)
                assert pid == external.pid and external.poll() is None and writer_held(home, SESSION)
                if case == 'different-holder':
                    assert managed_pid != pid and Path(f'/proc/{managed_pid}').exists()
                # Either client receiving TERM leaves this marker.
                assert not (home / 'terminal-closed').exists()
            else:
                expect_stop_row(t, home.name, 'Stopped', activity=True)
                if managed_writer:
                    t.wait(lambda: not Path(f'/proc/{pid}').exists())
                    assert (home / 'terminal-closed').is_file()
                    assert all(not writer_held(home, tid) for tid in rollouts)
                    if case == 'managed-after-release':
                        assert provider_released(home)
                t.expect('No open sessions')
            if case != 'different-holder':
                assert not state(home)['loaded']
            verify_conversations(saved, {home: project})
            assert rollout.read_text() == contents
        finally:
            if external is not None:
                external.terminate()
                external.wait(timeout=5)
            t.close()
            stop_terminal_host()


for scenario in sys.argv[2:] or CASES:
    if scenario not in CASES:
        raise ValueError(scenario)
    check(scenario)
    print(f'Stop recovery passed ({scenario}).', flush=True)
