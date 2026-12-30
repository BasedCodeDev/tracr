#!/usr/bin/env python3
"""Check native family relinking using disposable Codex homes and a loopback model.

Pass --test-binary to exercise Tracr's ignored native_family_relink test in
place of native relinking. Child selection leaves a sibling running. Parent
selection moves a closed family with a nested attached side chat.
"""
import argparse
from collections import defaultdict, deque
from contextlib import closing, contextmanager
from datetime import datetime
import http.server
import itertools
import json
from pathlib import Path
import socket
import subprocess
import threading
import time

import probe_codex_relocation as probe
from check_codex_live_move import write_proxy
from check_codex_release import Owner, connect
from diagnostics import run_cli, scratch_dir


def wait_for(description, read):
    deadline = time.monotonic() + 20
    while True:
        value = read()
        if value:
            return value
        if time.monotonic() >= deadline:
            raise AssertionError(f'Timed out waiting for {description}')
        time.sleep(.05)


class HeldTurn:
    def __init__(self):
        self.started = threading.Event()
        self.release = threading.Event()
        self.turn_id = None


class Model(http.server.ThreadingHTTPServer):
    def __init__(self):
        super().__init__(('127.0.0.1', 0), ModelRequest)
        self.actions = defaultdict(deque)
        self.pwd_calls = {}
        self.output = {}
        self.sequence = itertools.count()
        self.held_turns = []

    def __enter__(self):
        self.worker = threading.Thread(target=self.serve_forever, daemon=True)
        self.worker.start()
        return self

    def __exit__(self, *exc):
        for held in self.held_turns:
            held.release.set()
        self.shutdown()
        self.server_close()
        self.worker.join()

    def hold(self, tid):
        held = HeldTurn()
        self.held_turns.append(held)
        self.actions[tid].append(held)
        return held

    def reply(self, tid, turn_id, items):
        serial = next(self.sequence)
        for item in items:
            if item.get('type') == 'function_call_output':
                self.output[tid, item['call_id']] = item['output']
        actions = self.actions[tid]
        action = actions.popleft() if actions else None
        if isinstance(action, HeldTurn):
            action.turn_id = turn_id
            action.started.set()
            action.release.wait(180)
            action = None
        if action:
            name, params = action
            call = {'type': 'function_call', 'id': f'fc_{serial}', 'call_id': f'call_{serial}',
                    'name': name, 'arguments': json.dumps(params)}
            if name in {'spawn_agent', 'followup_task'}:
                call['namespace'] = 'collaboration'
            if name == 'exec_command':
                self.pwd_calls[tid] = call['call_id']
            return call
        return {'type': 'message', 'id': f'msg_{serial}', 'role': 'assistant', 'status': 'completed',
                'content': [{'type': 'output_text', 'text': 'Fixture finished.', 'annotations': []}]}


class ModelRequest(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'{"data":[]}')

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        metadata = json.loads(self.headers['x-codex-turn-metadata'])
        item = self.server.reply(metadata['thread_id'], metadata['turn_id'], request['input'])
        response = {'id': f"resp_{item['id']}", 'status': 'completed', 'output': [item],
                    'usage': {'input_tokens': 1, 'output_tokens': 1, 'total_tokens': 2}}
        events = [
            ('response.created', {'response': {'id': response['id'], 'status': 'in_progress', 'output': []}}),
            ('response.output_item.done', {'output_index': 0, 'item': item}),
            ('response.completed', {'response': response}),
        ]
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        try:
            for name, data in events:
                data['type'] = name
                self.wfile.write(f'event: {name}\ndata: {json.dumps(data)}\n\n'.encode())
                self.wfile.flush()
        except OSError:
            pass  # Interrupting the selected turn closes its pending model request.


@contextmanager
def shared_owner(binary, root, env):
    with socket.socket() as reservation:
        reservation.bind(('127.0.0.1', 0))
        port = reservation.getsockname()[1]
    wrapper = write_proxy(binary, root, port)
    with (root / 'daemon.log').open('w') as log:
        daemon = subprocess.Popen([binary, 'app-server', '--listen', f'ws://127.0.0.1:{port}'],
                                  env=env, cwd=root, stdout=log, stderr=log)
        try:
            def try_connect():
                if daemon.poll() is not None:
                    raise RuntimeError('Fixture app-server exited before accepting connections')
                try:
                    return connect(binary, env, port)
                except (OSError, RuntimeError):
                    return None

            with closing(wait_for('fixture daemon', try_connect)) as owner:
                yield owner, wrapper
        finally:
            daemon.terminate()
            try:
                daemon.wait(timeout=8)
            except subprocess.TimeoutExpired:
                daemon.kill()
                daemon.wait()


def turn(owner, tid, text):
    owner.call('turn/start', {'threadId': tid, 'input': [{'type': 'text', 'text': text, 'text_elements': []}]})


def idle(owner, tid):
    wait_for(f'idle thread {tid}', lambda: probe.read(owner, tid)['status']['type'] == 'idle')


def resume(owner, tid, **params):
    return owner.call('thread/resume', {'threadId': tid, 'excludeTurns': True, **params})


def relatives(owner, parent, edge, archived):
    kinds = ['subAgentThreadSpawn'] if edge == 'parentThreadId' else []
    page = owner.call('thread/list', {edge: parent, 'archived': archived, 'sourceKinds': kinds, 'limit': 100})
    assert not page.get('nextCursor'), 'Unexpectedly large fixture'
    return {row['id']: row for row in page['data']}


def followup(model, owner, parent, name, prompt):
    idle(owner, parent)
    model.actions[parent].append(('followup_task', {'target': name, 'message': prompt}))
    turn(owner, parent, prompt)


def create_family(binary, env, model, old, archived, *, nested_side=False, workspace=False, extra_chats=0):
    with closing(Owner(binary, env, standalone=True)) as owner:
        parent = owner.call('thread/start', {
            'cwd': str(old), 'historyMode': 'paginated', 'modelProvider': 'probe', 'model': 'probe',
            **({'approvalPolicy': 'on-request', 'approvalsReviewer': 'auto_review', 'sandbox': 'workspace-write'}
               if workspace else {'approvalPolicy': 'never', 'sandbox': 'read-only'}),
        })['thread']['id']
        children = {}
        for name in ('selected', 'sibling'):
            model.actions[parent].append(('spawn_agent', {'task_name': name, 'message': f'Initial {name} task'}))
            turn(owner, parent, f'Spawn {name}')
            children[name] = wait_for(f'spawned {name}', lambda: next((
                tid for tid in relatives(owner, parent, 'parentThreadId', False)
                if tid not in children.values()), None))
            idle(owner, parent)
            idle(owner, children[name])
        side_parent = children['selected'] if nested_side else parent
        side = owner.call('thread/fork', {'threadId': side_parent, 'attachToSource': True})['thread']['id']
        assert side in relatives(owner, side_parent, 'attachedToThreadId', False)
        turn(owner, side, 'Initial side chat turn')
        idle(owner, side)
        tids = {'parent': parent, 'child': children['selected'], 'sibling': children['sibling'], 'side': side}
        for i in range(extra_chats):
            tid = owner.call('thread/fork', {'threadId': parent, 'attachToSource': True})['thread']['id']
            turn(owner, tid, f'Side chat {i}')
            idle(owner, tid)
            tids[f'extra{i}'] = tid
        settings = {key: resume(owner, tid) for key, tid in tids.items()}
        history = {key: wait_for(f'saved {key} history', lambda: probe.history(owner, tids[key]))
                   for key in ('child', 'side')}
        if archived:
            for key in ('child', 'side'):
                owner.call('thread/archive', {'threadId': tids[key]})
        return tids, settings, history


def check_runtime(owner, tid, target, original):
    after = resume(owner, tid)
    assert after['cwd'] == after['thread']['cwd'] == str(target), after
    assert after['runtimeWorkspaceRoots'] == [str(target)], after
    for field in ('model', 'modelProvider', 'approvalPolicy', 'approvalsReviewer', 'sandbox', 'activePermissionProfile'):
        assert after.get(field) == original.get(field), field
    for field in ('id', 'source', 'parentThreadId', 'attachedToThreadId'):
        assert after['thread'].get(field) == original['thread'].get(field), field
    before = original['thread']['createdAt']
    observed = after['thread']['createdAt']
    if before != observed:
        # Match resumed_creation: only a child whose UUID allocation and own
        # first rollout header straddle one second can use the header time.
        thread = after['thread']
        assert thread.get('parentThreadId') or thread.get('attachedToThreadId'), thread['id']
        assert thread['id'] == tid and tid[14] == '7'
        allocated = int(tid[:13].replace('-', ''), 16)
        with Path(thread['path']).open() as stream:
            record = json.loads(stream.readline())
        assert record['type'] == 'session_meta' and record['payload']['id'] == tid
        written = round(datetime.fromisoformat(record['payload']['timestamp']).timestamp() * 1000)
        assert before == allocated // 1000 and observed == before + 1 == written // 1000
        assert 0 < written - allocated < 1000


def check_persisted(owner, tid, target):
    thread = probe.read(owner, tid)
    assert thread['id'] == tid and thread['cwd'] == str(target), thread
    records = (json.loads(line)['payload'] for line in Path(thread['path']).read_text().splitlines())
    settings = [r['thread_settings'] for r in records if r.get('type') == 'thread_settings_applied'
                and r.get('thread_id') == tid]
    assert settings[-1]['cwd'] == str(target) and settings[-1]['runtime_workspace_roots'] == [str(target)]
    for field in ('model', 'model_provider_id', 'approval_policy', 'approvals_reviewer', 'permission_profile'):
        assert settings[-1][field] == settings[0][field], field


def verify_pwd(model, owner, tid, target, parent=None):
    model.actions[tid].append(('exec_command', {'cmd': 'pwd -P', 'login': False}))
    if parent:
        followup(model, owner, parent, 'selected', 'Report the selected child working directory')
    else:
        turn(owner, tid, 'Report the side chat working directory')
    result = wait_for('pwd output for the new tool call', lambda: model.output.get((tid, model.pwd_calls.get(tid))))
    assert 'Process exited with code 0' in result and result.splitlines()[-1] == str(target), result
    idle(owner, tid)


def app_relink(test, env, root, wrapper, tids, archived, mode):
    fixture = {**tids, 'old': root / 'old', 'target': root / 'target', 'root': root, 'archived': int(archived), 'mode': mode}
    fixture_env = {'TRACR_TEST_FAMILY_' + key.upper(): str(value) for key, value in fixture.items()}
    result = subprocess.run([test, '--ignored', '--exact', 'native_family_relink', '--nocapture'],
                            env={**env, **fixture_env, 'TRACR_TEST_CODEX': str(wrapper)}, cwd=root,
                            capture_output=True, text=True, timeout=600 if mode == "cli-recovery" else 150)
    print(result.stdout + result.stderr, flush=True)
    assert result.returncode == 0 and '1 passed' in result.stdout, 'Tracr family acceptance failed'


@contextmanager
def fixture(root, *, default_unload=False):
    root.mkdir()
    env = probe.environment(root)
    old, target, temp = root / 'old', root / 'target', root / 'tmp'
    for directory in (old, target, temp):
        directory.mkdir()
    # Disposable homes use only the loopback model and local Git fixtures.
    # Codex may otherwise start a plugin catalog clone after the test exits.
    env.update(TMPDIR=str(temp), GIT_CEILING_DIRECTORIES=str(root),
               GIT_ALLOW_PROTOCOL='file', GIT_TERMINAL_PROMPT='0')
    config = root / 'codex/config.toml'
    with Model() as model:
        text = config.read_text()
        if default_unload:
            subprocess.run(["git", "init", "-q", old], env=env, check=True)
            text = text.replace('thread_unload_delay_secs = 1\n', '') + (
                '\n[projects.' + json.dumps(str(old)) + ']\ntrust_level = "trusted"\n'
                '\n[tui]\nscreen_reader_detection_done = true\n')
        config.write_text(text.replace('127.0.0.1:1/v1', f'127.0.0.1:{model.server_port}/v1')
                          + '\n[features]\nmulti_agent_v2=true\n')
        original_config = config.read_bytes()
        yield env, model, old, target
        assert config.read_bytes() == original_config


def check(binary, test, root, mode):
    archived = mode == 'archived'
    with fixture(root) as (env, model, old, target):
        tids, settings, history = create_family(binary, env, model, old, archived)
        parent, child, sibling, side = (tids[key] for key in ('parent', 'child', 'sibling', 'side'))
        with shared_owner(binary, root, env) as (owner, wrapper):
            assert not owner.call('thread/loaded/list', {})['data'], 'Expected closed parent and family'
            check_runtime(owner, parent, old, settings['parent'])
            sibling_turn = model.hold(sibling)
            followup(model, owner, parent, 'sibling', 'Run the independent sibling turn')
            assert sibling_turn.started.wait(15)
            selected_turn = None
            if not archived:
                selected_turn = model.hold(child)
                followup(model, owner, parent, 'selected', 'Run the selected turn')
                assert selected_turn.started.wait(15)
                if test and mode == 'active':
                    app_relink(test, env, root, wrapper, tids, archived, 'busy-parent')
            owner.call('thread/settings/update', {'threadId': parent, 'cwd': str(target)})
            wait_for('parent moved', lambda: resume(owner, parent)['cwd'] == str(target))
            check_runtime(owner, parent, target, settings['parent'])

            if test:
                app_relink(test, env, root, wrapper, tids, archived, mode)
            else:
                if selected_turn:
                    owner.call('turn/interrupt', {'threadId': child, 'turnId': selected_turn.turn_id})
                    idle(owner, child)
                    owner.call('thread/archive', {'threadId': child})
                assert child not in owner.call('thread/loaded/list', {})['data']
                owner.call('thread/unarchive', {'threadId': child})
                check_runtime(owner, child, target, settings['child'])
                if archived:
                    owner.call('thread/archive', {'threadId': child})

            # A child resume can itself refresh its inherited workspace. Read from
            # storage first so verification cannot accidentally finish the move.
            with closing(Owner(binary, env, standalone=True)) as reader:
                check_persisted(reader, child, target)
                assert child in relatives(reader, parent, 'parentThreadId', archived)
            if selected_turn:
                selected_turn.release.set()
                turns = owner.call('thread/turns/list', {'threadId': child})['data']
                assert any(t['id'] == selected_turn.turn_id and t['status'] == 'interrupted' for t in turns), turns
            assert child in relatives(owner, parent, 'parentThreadId', archived)
            if archived:
                owner.call('thread/unarchive', {'threadId': child})
            check_runtime(owner, child, target, settings['child'])

            # Attached forks retain their own cwd. Verify the no-override readback
            # before taking the explicit-cwd resume path for this relationship.
            if archived:
                owner.call('thread/unarchive', {'threadId': side})
            check_runtime(owner, side, old, settings['side'])
            if test and mode == 'active':
                app_relink(test, env, root, wrapper, tids, False, 'side-recovery')
            else:
                owner.call('thread/archive', {'threadId': side})
                owner.call('thread/unarchive', {'threadId': side})
                resume(owner, side, cwd=str(target), runtimeWorkspaceRoots=[str(target)])
            check_runtime(owner, side, target, settings['side'])
            with closing(Owner(binary, env, standalone=True)) as reader:
                for key in ('child', 'side'):
                    check_persisted(reader, tids[key], target)
                    after = probe.history(reader, tids[key])
                    assert all(item in after for item in history[key]), f'Lost original history for {key}'

            verify_pwd(model, owner, child, target, parent)
            verify_pwd(model, owner, side, target)
            if archived:
                for tid in (child, side):
                    owner.call('thread/archive', {'threadId': tid})
            assert probe.read(owner, sibling)['status']['type'] == 'active'
            check_runtime(owner, sibling, old, settings['sibling'])
            sibling_turn.release.set()
            idle(owner, sibling)
            turns = owner.call('thread/turns/list', {'threadId': sibling})['data']
            assert any(t['id'] == sibling_turn.turn_id and t['status'] == 'completed' for t in turns), turns

        with closing(Owner(binary, env, standalone=True)) as fresh:
            for key, edge in [('child', 'parentThreadId'), ('side', 'attachedToThreadId')]:
                tid = tids[key]
                check_persisted(fresh, tid, target)
                assert tid not in relatives(fresh, parent, edge, not archived)
                listed = relatives(fresh, parent, edge, archived)[tid]
                assert listed[edge] == parent and listed['cwd'] == str(target), listed
                after = probe.history(fresh, tid)
                assert all(item in after for item in history[key])
            check_persisted(fresh, parent, target)
            assert probe.read(fresh, sibling)['cwd'] == str(old)


def check_parent_turn(binary, test, root):
    with fixture(root, default_unload=True) as (env, model, old, target):
        tids, _, history = create_family(binary, env, model, old, False)
        parent, child = tids['parent'], tids['child']
        with shared_owner(binary, root, env) as (owner, wrapper):
            resume(owner, parent)
            active = model.hold(parent)
            turn(owner, parent, 'Hold the old workspace')
            assert active.started.wait(15)
            owner.call('thread/settings/update', {'threadId': parent, 'cwd': str(target)})
            wait_for('parent moved', lambda: resume(owner, parent)['cwd'] == str(target))
            app_relink(test, env, root, wrapper, tids, False, 'parent-turn')
            assert child in owner.call('thread/loaded/list', {})['data']
            assert probe.read(owner, child)['cwd'] == str(old)
            assert probe.read(owner, parent)['status']['type'] == 'active'
            active.release.set()
            idle(owner, parent)
            next_turn = model.hold(parent)
            turn(owner, parent, 'New turn at destination')
            assert next_turn.started.wait(15)
            app_relink(test, env, root, wrapper, tids, False, 'parent-turn-recovery')
            assert probe.read(owner, parent)['status']['type']=='active'
            next_turn.release.set()
            idle(owner, parent)
            with closing(Owner(binary, env, standalone=True)) as reader:
                check_persisted(reader, child, target)
                assert probe.history(reader, child) == history['child']
                assert probe.read(reader, tids['sibling'])['cwd'] == str(old)
            verify_pwd(model, owner, child, target, parent)


def check_entire_family(binary, test, root, mode):
    with fixture(root) as (env, model, old, target):
        tids, settings, history = create_family(
            binary, env, model, old, False, nested_side=True,
            extra_chats=12 if mode == 'cli-recovery' else 0)
        side = settings['side']['thread']
        assert side['parentThreadId'] is None and side['attachedToThreadId'] == tids['child']
        with shared_owner(binary, root, env) as (owner, wrapper):
            assert not owner.call('thread/loaded/list', {})['data']
            if test:
                app_relink(test, env, root, wrapper, tids, False, mode)
            else:
                resume(owner, tids['parent'], cwd=str(target), runtimeWorkspaceRoots=[str(target)])
                for key in ('child', 'sibling'):
                    resume(owner, tids[key])
                resume(owner, tids['side'], cwd=str(target), runtimeWorkspaceRoots=[str(target)])
            with closing(Owner(binary, env, standalone=True)) as reader:
                for tid in tids.values():
                    check_persisted(reader, tid, target)
            for key, tid in tids.items():
                check_runtime(owner, tid, target, settings[key])
            verify_pwd(model, owner, tids['child'], target, tids['parent'])
            verify_pwd(model, owner, tids['side'], target)
        with closing(Owner(binary, env, standalone=True)) as fresh:
            for tid in tids.values():
                check_persisted(fresh, tid, target)
            spawned = relatives(fresh, tids['parent'], 'parentThreadId', False)
            assert tids['child'] in spawned and tids['sibling'] in spawned
            attached = relatives(fresh, tids['child'], 'attachedToThreadId', False)
            assert tids['side'] in attached
            for key, original in history.items():
                after = probe.history(fresh, tids[key])
                assert all(item in after for item in original)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--codex', type=Path, required=True, help='Path to the actual Codex binary')
    parser.add_argument('--test-binary', type=Path, help='Tracr integration test executable')
    parser.add_argument('--case', action='append', choices=('active', 'archived', 'parent', 'recovery', 'child-recovery', 'parent-turn-recovery', 'cli-recovery'))
    parser.add_argument('--keep-temp', action='store_true', help='Retain the disposable Codex home')
    args = parser.parse_args()
    binary = str(args.codex.resolve(strict=True))
    test = args.test_binary.resolve(strict=True) if args.test_binary else None
    scratch = Path(__file__).resolve().parents[1] / '.tmp'
    scratch.mkdir(exist_ok=True)
    root = Path(scratch_dir(prefix='family-relink-', dir=scratch))
    print('Evidence', root, flush=True)
    results = {}
    for case in args.case or (('active', 'archived', 'parent', 'recovery', 'child-recovery', 'parent-turn-recovery', 'cli-recovery') if test else ('active', 'archived', 'parent')):
        if case.endswith('recovery') and not test:
            parser.error('recovery requires --test-binary')
        if case == 'parent-turn-recovery':
            check_parent_turn(binary, test, root / case)
        elif case in ('parent', 'recovery', 'cli-recovery'):
            check_entire_family(binary, test, root / case, case)
        else:
            check(binary, test, root / case, case)
        results[case] = 'passed'
        (root / 'results.json').write_text(json.dumps(results, indent=2) + '\n')
        print(f'{case} family relink passed', flush=True)
    return 0


if __name__ == '__main__':
    raise SystemExit(run_cli(main))
