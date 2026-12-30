"""Exercise Delete on real Codex sessions in disposable homes with no credentials."""
import argparse
import datetime
from contextlib import closing, contextmanager, ExitStack
import fcntl
import json
import os
from pathlib import Path
import subprocess
import time

import check_codex_family_relink as family
from check_codex_release import Owner
from diagnostics import run_cli, scratch_dir
import probe_codex_relocation as probe
from pty_support import Terminal
from real_check import ready, history_visible

DELETE = b'\x1b[3~'
ACTIVITY = b'\x1b~'


def writer_held(home, tid):
    return locked(home / 'thread-writer-locks' / (tid + '.lock'))


def locked(path):
    try:
        with path.open() as lock:
            fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
            return False
    except FileNotFoundError:
        return False
    except BlockingIOError:
        return True


def check_state(observer, home, tid, expected):
    page = observer.call('thread/loaded/list', {})
    assert not page.get('nextCursor'), page
    actual = tid in page['data'], writer_held(home, tid)
    assert actual == (expected, expected), (tid, 'loaded, writer', actual, 'expected', expected)


@contextmanager
def runtime(root, env, args):
    home = root / 'codex'
    with (root / 'daemon.log').open('w') as log:
        daemon = subprocess.Popen([args.codex, 'app-server', '--listen', 'unix://'],
                                  env=env, cwd=root, stdout=log, stderr=log)

    def connect():
        def attempt():
            if daemon.poll() is not None:
                raise RuntimeError((root / 'daemon.log').read_text()[-1500:])
            try:
                return Owner(args.codex, env)
            except (OSError, RuntimeError):
                return None
        return family.wait_for('disposable daemon', attempt)
    try:
        with closing(connect()) as observer:
            command = [args.tracr, '--codex-home', str(home), '--codex-bin', args.codex, str(root / 'old')]
            yield home, command, observer, connect
            assert daemon.poll() is None
    finally:
        if daemon.poll() is None:
            daemon.terminate()
            try:
                daemon.wait(timeout=10)
            except subprocess.TimeoutExpired:
                daemon.kill()
                daemon.wait()


def terminal_client(home, tid):
    for proc in Path('/proc').glob('[0-9]*'):
        try:
            if (tid.encode() in (proc / 'cmdline').read_bytes().split(b'\0')
                    and b'CODEX_HOME=' + os.fsencode(home) in (proc / 'environ').read_bytes().split(b'\0')
                    and os.readlink(proc / 'fd/0').startswith('/dev/pts/')):
                return proc
        except OSError:
            continue
    return None


def move_after_selection(observer, tid, target):
    # Keep Activity open on the old row while another client moves the session.
    target.mkdir(exist_ok=True)
    observer.call('thread/settings/update', {'threadId': tid, 'cwd': str(target)})
    family.wait_for('live move', lambda: probe.read(observer, tid)['cwd'] == str(target))


def stale_row_failure(t, observer, home, tid):
    t.wait(lambda: 'Session changed' in t.text() and 'before release' in t.text())
    check_state(observer, home, tid, True)


def managed(root, args, mode):
    fixture = probe.prepare_fixture(args.codex, root, 'legacy' if mode in ('unsaved', 'moved') else mode)
    env, tid = fixture['env'], fixture['baseline']['id']
    cwd = str(root / 'old')
    config = root / 'codex/config.toml'
    config.write_text(config.read_text().replace('thread_unload_delay_secs = 1\n', '') +
                      '\n[projects.' + json.dumps(cwd) + ']\ntrust_level = "trusted"\n\n[tui]\nscreen_reader_detection_done = true\n')
    before = config.read_bytes()
    with runtime(root, env, args) as (home, command, observer, connect):
        check_state(observer, home, tid, False)
        with ExitStack() as stack, closing(Terminal(command, env)) as t:
            t.wait(lambda: ready(t.text(), tid, cwd))
            t.send(b'\r')
            t.wait(lambda: history_visible(t.text(), fixture['expected_messages']))
            check_state(observer, home, tid, True)
            t.send(ACTIVITY)
            t.expect('Activity panel (1)')
            proc = family.wait_for('managed terminal client', lambda: terminal_client(home, tid))
            if mode == 'unsaved':
                peer = stack.enter_context(closing(probe.Server(args.codex, root, env)))
                blank = peer.call('thread/start', {'cwd': cwd})['thread']['id']
                assert writer_held(home, blank)
                assert blank not in observer.call('thread/loaded/list', {})['data']
            if mode == 'moved':
                move_after_selection(observer, tid, root / 'moved')
                (root / 'old').rename(root / 'retired-worktree')
            t.send(DELETE)
            if args.expect_regression and mode == 'moved':
                stale_row_failure(t, observer, home, tid)
                assert proc.exists()
                return
            if args.expect_regression and mode == 'unsaved':
                t.wait(lambda: 'threadnotloaded:' + blank in ''.join(t.text().replace('│', '').split()))
                check_state(observer, home, tid, True)
                assert proc.exists() and writer_held(home, blank)
                return
            if args.expect_regression:
                t.expect('retained a writer after Stop')
                check_state(observer, home, tid, True)
                assert not proc.exists()
                return
            family.wait_for('terminal exit', lambda: not proc.exists())
            t.expect('Stopped')
            check_state(observer, home, tid, False)
            if mode == 'unsaved':
                assert blank in peer.call('thread/loaded/list', {})['data']
                assert writer_held(home, blank)
            t.expect('No open sessions')
            with closing(connect()) as reopened:
                restored = family.resume(reopened, tid)
                assert restored['thread']['id'] == tid
                if mode == 'moved':
                    assert restored['cwd'] == str(root / 'moved')
                assert probe.history(reopened, tid) == fixture['history_before']
                check_state(observer, home, tid, True)
        assert before == config.read_bytes()


def interrupt_restore(root, command, tid):
    # Drop the daemon's archive acknowledgement. All requests are native.
    proxy = root / 'drop-ack'
    proxy.write_text(f"""#!/usr/bin/env python3
import os, subprocess, sys
from pathlib import Path
binary = {command[-2]!r}
if sys.argv[1:3] != ['app-server', 'proxy']:
    os.execv(binary, [binary, *sys.argv[1:]])
with subprocess.Popen([binary, *sys.argv[1:]], stdout=subprocess.PIPE) as child:
    while data := child.stdout.read1():
        if list(Path(os.environ['CODEX_HOME'], 'archived_sessions').glob('*{tid}*')):
            child.terminate()
            break
        sys.stdout.buffer.write(data)
        sys.stdout.buffer.flush()
""")
    proxy.chmod(0o700)
    return [*command[:-2], str(proxy), command[-1]]


def delete_family(root, args, case):
    with family.fixture(root, default_unload=True) as (env, model, old, _):
        tids, settings, _ = family.create_family(args.codex, env, model, old, False)
        with runtime(root, env, args) as (home, command, observer, connect):
            with closing(connect()) as owner:
                for tid in tids.values():
                    family.resume(owner, tid)
            for tid in tids.values():
                check_state(observer, home, tid, True)
            history = {name: probe.history(observer, tid) for name, tid in tids.items()}
            target = 'Selected' if case in ('child', 'recovery') else 'Spawn selected'
            expected = {'child'} if case in ('child', 'recovery') else {'parent', 'child', 'sibling'}
            if case == 'side':
                target, expected = 'Side under test', {'side'}
                observer.call('thread/name/set', {'threadId': tids['side'], 'name': target})
            journal = root / 'state/tracr/stop-recovery/pending.json'
            if case == 'recovery':
                tid = tids['child']
                with closing(Terminal(interrupt_restore(root, command, tid), env)) as t:
                    t.expect('Idle')
                    t.send(ACTIVITY)
                    t.expect('Activity panel')
                    t.select_open_session(target)
                    t.send(DELETE)
                    t.wait(lambda: journal.exists() and bool(list((home / 'archived_sessions').glob(f'*{tid}*'))),
                           timeout=45)
                check_state(observer, home, tid, False)
                with closing(Terminal(command, env)) as t:
                    t.wait(lambda: not journal.exists(), timeout=25)
                    check_state(observer, home, tid, False)
                    assert '/archived_sessions/' not in probe.read(observer, tid)['path']
                    assert probe.history(observer, tid) == history['child']
                    check_state(observer, home, tids['parent'], True)
                return
            with closing(Terminal(command, env)) as t:
                t.expect('Idle')
                t.send(ACTIVITY)
                t.expect('Activity panel')
                t.select_open_session(target)
                t.send(DELETE)
                remaining = len(tids) - len(expected)
                t.wait(lambda: f'Activity panel ({remaining})' in t.text()
                       and all(not writer_held(home, tids[name]) for name in expected), timeout=45)
                t.wait(lambda: 'Stopped' in t.text())
                assert not journal.exists()
                for name, tid in tids.items():
                    check_state(observer, home, tid, name not in expected)
                    assert '/archived_sessions/' not in probe.read(observer, tid)['path']
                for name, before in history.items():
                    assert probe.history(observer, tids[name]) == before, name
                with closing(connect()) as fresh:
                    for name in sorted(expected, key=lambda name: name != 'parent'):
                        result = family.resume(fresh, tids[name])
                        assert result['thread']['id'] == tids[name]
                        for field in ('activePermissionProfile', 'sandbox', 'approvalPolicy'):
                            assert result.get(field) == settings[name].get(field), field


def live_work(root, args, case):
    with family.fixture(root, default_unload=True) as (env, model, old, _):
        with runtime(root, env, args) as (home, command, observer, connect), closing(connect()) as owner:
            def start(title):
                tid = owner.call('thread/start', {
                    'cwd': str(old), 'modelProvider': 'probe', 'model': 'probe',
                    'approvalPolicy': 'never', 'sandbox': 'workspace-write' if case == 'command' else 'read-only',
                })['thread']['id']
                initial = model.hold(tid)
                family.turn(owner, tid, title)
                assert initial.started.wait(15)
                initial.release.set()
                family.idle(owner, tid)
                return tid

            other = start('Keep running')
            unrelated = model.hold(other)
            family.turn(owner, other, 'Keep this turn')
            assert unrelated.started.wait(15)
            tid = start('Target session')
            if case == 'active':
                turn = model.hold(tid)
                family.turn(owner, tid, 'Interrupt this turn')
                assert turn.started.wait(15)
            elif case == 'command':
                model.actions[tid].append(('exec_command', {
                    'cmd': 'exec flock -F stop-test.lock sleep 120', 'login': False, 'yield_time_ms': 500,
                }))
                family.turn(owner, tid, 'Run background command')
                family.wait_for('command response', lambda: model.output.get((tid, model.pwd_calls.get(tid))))
                assert 'Process running' in model.output[tid, model.pwd_calls[tid]]
                family.wait_for('background terminal', lambda: owner.call(
                    'thread/backgroundTerminals/list', {'threadId': tid, 'limit': 100})['data'])
                family.idle(owner, tid)
                command_lock = old / 'stop-test.lock'
                assert locked(command_lock)
                process = owner.call('thread/backgroundTerminals/list', {'threadId': tid})['data'][0]
                before = probe.history(observer, tid)
                assert before
                # Force final command persistence across a timestamp boundary.
                time.sleep(1.1)
            if case in ('active', 'command'):
                owner.call('thread/unsubscribe', {'threadId': tid})
            check_state(observer, home, tid, True)
            with closing(Terminal(command, env)) as t:
                t.expect('Target session')
                t.send(ACTIVITY)
                t.expect('Activity panel')
                t.select_open_session('Target session')
                if case == 'moved-attached':
                    before = probe.history(observer, tid)
                    assert before
                    move_after_selection(owner, tid, root / 'target')
                t.send(DELETE)
                if args.expect_regression and case == 'moved-attached':
                    stale_row_failure(t, observer, home, tid)
                elif args.expect_regression:
                    t.wait(lambda: 'metadata changed during release' in t.text(), timeout=35)
                elif case == 'changed':
                    t.expect('Releasing')
                    turn = model.hold(tid)
                    family.turn(owner, tid, 'New work during release')
                    assert turn.started.wait(15)
                    t.expect('Still running')
                    check_state(observer, home, tid, True)
                    assert probe.read(observer, tid)['status']['type'] == 'active'
                else:
                    t.wait(lambda: 'Stopped' in t.text(), timeout=35)
                    check_state(observer, home, tid, False)
                    assert '/archived_sessions/' not in probe.read(observer, tid)['path']
                if case == 'moved-attached':
                    assert probe.history(observer, tid) == before
                    assert probe.read(observer, tid)['cwd'] == str(root / 'target')
                if case == 'command':
                    family.wait_for('command exit', lambda: not locked(command_lock))
                    check_state(observer, home, tid, False)
                    saved = probe.history(observer, tid)
                    assert saved[:len(before)] == before
                    last = saved[-1]['item']
                    assert last['type'] == 'commandExecution' and last['processId'] == process['processId']
                    assert last['id'] == process['itemId'] and last['completedAtMs']
                check_state(observer, home, other, True)
                assert probe.read(observer, other)['status']['type'] == 'active'


def boundary_pair(owner, old):
    # Capture a real UUID allocation and rollout header on opposite sides
    # of a second. Only fixture creation loops. Each move is attempted once.
    for attempt in range(30):
        parent = owner.call('thread/start', {
            'cwd': str(old), 'historyMode': 'paginated', 'modelProvider': 'probe',
            'model': 'probe', 'approvalPolicy': 'never', 'sandbox': 'read-only',
        })['thread']['id']
        family.turn(owner, parent, 'Boundary parent')
        family.idle(owner, parent)
        time.sleep((.992 - .001 * (attempt % 10) - time.time()) % 1)
        row = owner.call('thread/fork', {'threadId': parent, 'attachToSource': True})['thread']
        side = row['id']
        family.turn(owner, side, 'Initial side chat turn')
        family.idle(owner, side)
        with Path(probe.read(owner, side)['path']).open() as rollout:
            header = json.loads(rollout.readline())['payload']
        stamp = datetime.datetime.fromisoformat(header['timestamp']).timestamp()
        if header['id'] == side and int(stamp) == row['createdAt'] + 1:
            return {'parent': parent, 'side': side}
    raise AssertionError('Could not create a side chat across a second boundary')


def move(root, args, boundary=False):
    with family.fixture(root, default_unload=True) as (env, model, old, target):
        if not boundary:
            tids, _, _ = family.create_family(args.codex, env, model, old, False)
        with runtime(root, env, args) as (home, command, observer, connect), closing(connect()) as owner:
            if boundary:
                tids = boundary_pair(owner, old)
            else:
                family.resume(owner, tids['parent'])
                family.resume(owner, tids['side'])
            parent, side = tids['parent'], tids['side']
            turn = model.hold(side)
            family.turn(owner, side, 'Block relocation')
            assert turn.started.wait(15)

            def invoke(*flags, caller=None):
                result = subprocess.run([*command[:-1], 'move-session', parent, str(target),
                                         '--from', str(old), '--family', *flags],
                                        env={**env, 'CODEX_THREAD_ID': caller or parent},
                                        cwd=root, capture_output=True, text=True, timeout=150)
                assert result.stdout, result.stderr
                return json.loads(result.stdout)

            preview = invoke('--dry-run')
            assert preview['status'] == 'preview', preview
            token = preview['stop_blockers_token']
            assert side in preview['family_review']
            assert invoke()['status'] == 'rejected'
            assert invoke('--stop-blockers', token, caller=side)['status'] == 'rejected'
            turn.release.set()
            family.idle(owner, side)
            next_turn = model.hold(side)
            family.turn(owner, side, 'Different work after preview')
            assert next_turn.started.wait(15)
            assert invoke('--stop-blockers', token)['status'] == 'rejected'
            token = invoke('--dry-run')['stop_blockers_token']
            assert probe.read(observer, side)['status']['type'] == 'active'
            assert probe.read(observer, parent)['cwd'] == str(old)
            result = invoke('--stop-blockers', token)
            if args.expect_regression:
                assert result['status'] == 'unresolved' and result['error'] == 'Native conversation identity changed.', result
                assert probe.read(observer, side)['cwd'] == str(target)
                return
            assert result['status'] == 'moved', result
            for tid in tids.values():
                thread = probe.read(observer, tid)
                assert thread['cwd'] == str(target), thread['cwd']
                assert '/archived_sessions/' not in thread['path']
            assert probe.read(observer, side)['status']['type'] == 'idle'
            check_state(observer, home, side, True)
            family.verify_pwd(model, owner, side, target)


def submit(cli, prompt):
    cli.send(prompt.encode())
    cli.expect(prompt)
    time.sleep(.5)  # Let Codex finish grouping pasted text before Enter.
    cli.send(b'\r')


def delete_standalone(t, cli, observer, home, tids, model, case, baseline):
    tid, side = tids['parent'], tids['shared']
    saved = {mid: probe.history(observer, mid) for mid in tids.values()}
    locks = list((home / 'thread-writer-locks').glob('*.lock'))
    assert sum(map(locked, locks)) >= 4  # Both chats and their guardians.
    t.send(ACTIVITY)
    t.expect('Activity panel')
    t.select_open_session('Verify the side directory' if case == 'delete-side' else 'Check the working directory')
    t.send(DELETE)
    if baseline:
        t.expect('External holder')
        assert cli.child.poll() is None
        for mid in (tid, side):
            assert mid not in observer.call('thread/loaded/list', {})['data']
            assert writer_held(home, mid)
        return
    t.expect('Standalone Codex (PID ' + str(cli.child.pid))
    t.expect('Verify the side directory')
    assert cli.child.poll() is None
    if case == 'delete-busy':
        changed = model.hold(side)
        submit(cli, 'Start new side work')
        assert changed.started.wait(15)
        t.send(b'\t\r')
        t.expect('is busy')
        assert cli.child.poll() is None and all(writer_held(home, mid) for mid in (tid, side))
        changed.release.set()
        cli.wait(lambda: 'Fixture finished.' in cli.text())
        time.sleep(1)
        assert cli.child.poll() is None and writer_held(home, side)
        return
    t.send(b'\t\r')
    t.expect('Stopped')
    assert cli.child.poll() is not None
    assert not any(map(locked, locks))
    for mid, history in saved.items():
        check_state(observer, home, mid, False)
        assert probe.history(observer, mid) == history
        assert '/archived_sessions/' not in probe.read(observer, mid)['path']
    for mid in (tid, side):
        assert family.resume(observer, mid)['thread']['id'] == mid
        assert probe.history(observer, mid) == saved[mid]


@contextmanager
def trust_fixture(home, target, env, untrusted):
    if not untrusted:
        yield
        return
    subprocess.run(['git', 'init', '-q', target], env=env, check=True)
    config = home / 'config.toml'
    original = config.read_text()
    prefix, projects = original.split('[projects.', 1)
    temporary = prefix + '[tui]' + projects.split('[tui]', 1)[1]
    config.write_text(temporary)
    try:
        yield
        assert config.read_text() == temporary
    finally:
        config.write_text(original)


def standalone(root, args, case):
    mixed = case == 'mixed'
    shared = case in ('shared', 'shared-busy', 'untrusted', 'delete-shared', 'delete-side', 'delete-busy')
    with family.fixture(root, default_unload=True) as (env, model, old, _):
        env['HOME'] = str(old)
        target = old / 'Projects' / 'Based.TracrPips'
        target.mkdir(parents=True)
        if args.interrupted_by:
            with closing(Owner(args.codex, env, standalone=True)) as owner:
                parent = owner.call('thread/start', {
                    'cwd': str(old), 'historyMode': 'paginated', 'modelProvider': 'probe',
                    'model': 'probe', 'approvalPolicy': 'on-request',
                    'approvalsReviewer': 'auto_review', 'sandbox': 'workspace-write',
                })['thread']['id']
                for prompt in ('Initial parent', 'Second turn'):
                    family.turn(owner, parent, prompt)
                    family.idle(owner, parent)
                tids = {'parent': parent}
        else:
            tids, _, _ = family.create_family(args.codex, env, model, old, False, workspace=not mixed)
        tid = tids['parent']
        with runtime(root, env, args) as (home, command, observer, _):
            client = [args.codex, '--no-daemon', '--no-alt-screen', '--approve-for-me',
                      '-C', str(old), 'resume', tid]
            with closing(Terminal(client, env, start_tab=None, keep_project_prompt=True)) as cli:
                cli.wait(lambda: writer_held(home, tid) and 'Ask Codex' in cli.text(), timeout=25)
                model.actions[tid].append(('exec_command', {
                    'cmd': 'pwd', 'login': False, 'sandbox_permissions': 'require_escalated',
                    'justification': 'Verify the fixture folder',
                }))
                submit(cli, 'Check the working directory')
                cli.wait(lambda: tid in model.pwd_calls and (tid, model.pwd_calls[tid]) in model.output, timeout=20)
                cli.wait(lambda: cli.text().count("Fixture finished.") >= (1 if args.interrupted_by else 3))
                if shared:
                    submit(cli, '/side Verify the side directory')
                    cli.wait(lambda: 'Side 1/1' in cli.text() and 'Fixture finished.' in cli.text())
                    side, = set(family.relatives(observer, tid, 'attachedToThreadId', False)) - set(tids.values())
                    tids['shared'] = side
                    assert writer_held(home, side)
                    model.actions[side].append(('exec_command', {
                        'cmd': 'pwd', 'login': False, 'sandbox_permissions': 'require_escalated',
                        'justification': 'Verify the side chat folder',
                    }))
                    submit(cli, 'Check this side chat')
                    cli.wait(lambda: side in model.pwd_calls and (side, model.pwd_calls[side]) in model.output)
                    cli.wait(lambda: cli.text().count('Fixture finished.') >= 2)
                # CLI output can precede the final guardian and title writes.
                # Start the review only after the saved family stops changing.
                def snapshot():
                    return [(row['updatedAt'], Path(row['path']).stat().st_size)
                            for row in (probe.read(observer, mid) for mid in tids.values())]

                def settled():
                    before = snapshot()
                    time.sleep(1)
                    return before == snapshot()
                family.wait_for('saved standalone turns', settled)
                assert tid not in observer.call('thread/loaded/list', {})['data']
                first = [args.interrupted_by, *command[1:]] if args.interrupted_by else command
                with trust_fixture(home, target, env, case == 'untrusted'), closing(Terminal(first, env)) as t:
                    t.expect('Check the working directory')
                    t.inspect('ID: ' + tid)
                    if case.startswith('delete-'):
                        delete_standalone(t, cli, observer, home, tids, model, case, args.expect_regression)
                        return
                    t.action('Move session')
                    t.expect('Review move')
                    t.send(b'\t~/Projects/Based.TracrPips\r')
                    if mixed:
                        t.expect('risk granting write access')
                        assert cli.child.poll() is None and writer_held(home, tid)
                        assert probe.read(observer, tid)['cwd'] == str(old)
                        return
                    t.expect('Close standalone client')
                    t.expect('Internal guardians: 2' if shared else 'Internal guardians: 1')
                    if shared:
                        t.expect('Also closes side chat')
                    history = {mid: probe.history(observer, mid) for mid in tids.values()}
                    assert cli.child.poll() is None and writer_held(home, tid)
                    t.send(b'\r')  # Back is the safe default.
                    t.expect('Review move')
                    assert cli.child.poll() is None and writer_held(home, tid)
                    t.send(b'\r')
                    t.expect('Close standalone client')
                    if case == 'shared-busy':
                        changed = model.hold(side)
                        submit(cli, 'Start new side work')
                        assert changed.started.wait(15)
                        t.send(b'\t\r')
                        t.expect('is busy')
                        assert cli.child.poll() is None
                        for mid in (tid, side):
                            assert writer_held(home, mid)
                            assert probe.read(observer, mid)['cwd'] == str(old)
                        changed.release.set()
                        return
                    t.send(b'\t\r')
                    t.wait(lambda: 'Stop and relink' in t.text() or 'Relink failed' in t.text(), timeout=30)
                    assert 'Stop and relink' in t.text(), (cli.child.poll(), writer_held(home, tid), t.text()[-2100:])
                    assert cli.child.poll() is not None and not writer_held(home, tid)
                    if shared:
                        assert not writer_held(home, side)
                    assert probe.read(observer, tid)['cwd'] == str(old)
                    t.send(b'\r')
                    t.wait(lambda: 'Session relinked and verified.' in t.text() or 'Relink failed' in t.text(), timeout=60)
                    if args.expect_regression or args.interrupted_by:
                        t.expect('unexpected sandbox')
                        t.send(b'\x1b')
                        t.wait(lambda: 'Relink failed' not in t.text())
                        t.action('Inspect/recover relocation')
                        t.expect('Resume relink')
                        t.send(b'\r')
                        t.wait(lambda: 'Read only on resume' in t.text(), timeout=60)
                        assert probe.read(observer, tid)['cwd'] == str(target)
                        if args.interrupted_by:
                            assert probe.read(observer, side)['cwd'] == str(target)
                            journal, = (root / 'state/tracr/family-relinks').glob('*.json')
                            pending = journal.read_bytes()
                            with closing(Terminal(command, env)) as recovery:
                                recovery.expect('unfinished relocation')
                                recovery.action('Inspect/recover relocation')
                                recovery.wait(lambda: 'Resume relink' in recovery.text() or 'Relink failed' in recovery.text())
                                assert 'Keep read-only' in recovery.text(), recovery.text()[-1700:]
                                recovery.send(b'\x1b')
                                recovery.wait(lambda: 'Resume relink' not in recovery.text())
                                assert journal.read_bytes() == pending
                                recovery.action('Inspect/recover relocation')
                                recovery.expect('Keep read-only')
                                recovery.send(b'\r')
                                recovery.expect('Session relinked and verified.')
                                assert json.loads(journal.read_bytes())['finished']
                            for mid in tids.values():
                                assert probe.history(observer, mid) == history[mid]
                                assert probe.read(observer, mid)['cwd'] == str(target)
                                assert family.resume(observer, mid)['sandbox']['type'] == 'readOnly'
                            return
                        assert probe.read(observer, side)['cwd'] == str(old)
                        return
                    assert 'Relink failed' not in t.text(), t.text()[-2100:]
                    for member in tids.values():
                        assert probe.read(observer, member)['cwd'] == str(target)
                        assert probe.history(observer, member) == history[member]
                    if case == 'untrusted':
                        for mid in (tid, side):
                            restored = family.resume(observer, mid)
                            assert restored['cwd'] == str(target)
                            assert restored['runtimeWorkspaceRoots'] == [str(target)]
                            assert restored['sandbox']['type'] == 'workspaceWrite'
                            assert restored['activePermissionProfile']['id'] == ':workspace'
                            assert restored['approvalsReviewer'] == 'auto_review'


STANDALONE = ('delete-shared', 'delete-side', 'delete-busy', 'untrusted',
              'shared', 'shared-busy', 'standalone', 'mixed')
CASES = (*STANDALONE, 'moved', 'moved-attached', 'unsaved', 'move', 'boundary', 'legacy', 'paginated', 'family', 'child',
         'side', 'recovery', 'active', 'command', 'attached', 'changed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--codex', required=True)
    parser.add_argument('--tracr', default='target/debug/tracr')
    parser.add_argument('--case', action='append', choices=CASES)
    parser.add_argument('--expect-regression', action='store_true')
    parser.add_argument('--interrupted-by', help='Use a pre-fix binary to create a failed parent and side chat move')
    args = parser.parse_args()
    if args.interrupted_by:
        if args.case != ['untrusted'] or args.expect_regression:
            parser.error('--interrupted-by requires --case untrusted and a recovery build')
        args.interrupted_by = str(Path(args.interrupted_by).resolve(strict=True))
    regressions = {'moved', 'moved-attached', 'legacy', 'unsaved', 'delete-shared', 'untrusted',
                   'command', 'boundary'}
    if args.expect_regression and (not args.case or set(args.case) - regressions):
        parser.error('Choose an explicit regression case and its pre-fix executable')
    args.codex = str(Path(args.codex).resolve(strict=True))
    args.tracr = str(Path(args.tracr).resolve(strict=True))
    root = Path(scratch_dir(prefix='stop-'))
    for name in args.case or CASES:
        if name in STANDALONE:
            standalone(root / name, args, name)
        elif name in ('move', 'boundary'):
            move(root / name, args, name == 'boundary')
        elif name in ('family', 'child', 'side', 'recovery'):
            delete_family(root / name, args, name)
        elif name in ('moved', 'unsaved', 'legacy', 'paginated'):
            managed(root / name, args, name)
        else:
            live_work(root / name, args, name)
        print(name, 'failure reproduced' if args.expect_regression else 'passed', flush=True)


if __name__ == '__main__':
    raise SystemExit(run_cli(main))
