#!/usr/bin/env python3
"""Exercise session management and worktree discard against a faultable or real Codex."""
import base64
import hashlib
import json
import os
import re
from pathlib import Path
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import time
from uuid import UUID

from pty_support import Terminal, fixture_daemon


def expect_selected_worktree(terminal, label):
    terminal.workspace_tab('Projects')
    pattern = re.compile(r'│>[▾▸│ ]*[├└]─ ⑂ ' + re.escape(label) + r'(?= )')
    terminal.wait(lambda: pattern.search(terminal.text()))
    terminal.workspace_tab('Sessions')


def open_discard(terminal):
    terminal.action('Discard worktree')


def save_state(store, state):
    replacement = store.with_suffix('.replacement')
    replacement.write_text(json.dumps(state))
    replacement.replace(store)


def fake_proxy(store):
    if not json.loads(store.read_text()).get('shared'):
        return
    stream, output = sys.stdin.buffer, sys.stdout.buffer
    stream.readline()
    headers = {}
    while line := stream.readline().strip():
        name, value = line.split(b':', 1)
        headers[name.lower()] = value.strip()
    accept = base64.b64encode(hashlib.sha1(headers[b'sec-websocket-key']
                              + b'258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest())
    output.write(b'HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n'
                 b'Sec-WebSocket-Accept: ' + accept + b'\r\n\r\n')
    output.flush()
    while header := stream.read(2):
        opcode, size = header[0] & 15, header[1] & 127
        if size in (126, 127):
            size = int.from_bytes(stream.read(2 if size == 126 else 8), 'big')
        mask = stream.read(4) if header[1] & 128 else None
        payload = stream.read(size)
        if opcode == 8:
            return
        if opcode != 1:
            continue
        if mask:
            payload = bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))
        request = json.loads(payload)
        if 'id' not in request:
            continue
        state = json.loads(store.read_text())
        shared = state.get('shared', {})
        method = request['method']
        params = request.get('params', {})
        tid = params.get('threadId')
        result = {}
        if method == 'initialize':
            result = {'codexHome': str(store.parent)}
        elif method == 'thread/loaded/list':
            result = {'data': list(shared.get('loaded', {})), 'nextCursor': None}
        elif method == 'thread/read':
            threads = {**state['chats'], **shared.get('unsaved', {})}
            result = {'thread': dict(threads[tid], status=shared['loaded'][tid])}
        elif method == 'thread/backgroundTerminals/list':
            result = {'data': shared.get('terminals', []), 'nextCursor': None}
        elif method in ('thread/resume', 'thread/unsubscribe'):
            assert tid in shared['loaded'], request
            assert shared['loaded'][tid] == {'type': 'idle'}, request
            with (store.parent / 'release.log').open('a') as log:
                print(method, file=log)
            if method == 'thread/resume':
                assert params['config'] == {'thread_unload_delay_secs': 0}, request
                cwd = state['chats'][tid]['cwd']
                result = {'thread': state['chats'][tid], 'cwd': cwd, 'runtimeWorkspaceRoots': [cwd],
                          'sandbox': {'type': 'readOnly', 'networkAccess': False},
                          'model': 'probe', 'modelProvider': 'probe', 'approvalPolicy': 'never',
                          'activePermissionProfile': None}
            elif not shared.get('attached'):
                del shared['loaded'][tid]
                save_state(store, state)
        else:
            raise AssertionError(request)
        response = json.dumps({'id': request['id'], 'result': result}).encode()
        prefix = bytes([129, len(response)]) if len(response) < 126 else bytes([129, 126]) + struct.pack('!H', len(response))
        output.write(prefix + response)
        output.flush()


def fake():
    store = Path(os.environ['CODEX_HOME']) / 'threads.json'
    if 'proxy' in sys.argv:
        fake_proxy(store)
        return
    for line in sys.stdin:
        request = json.loads(line)
        if 'id' not in request:
            continue
        state = json.loads(store.read_text())
        method = request['method']
        params = request.get('params', {})
        tid = params.get('threadId')
        chats = state['chats']
        result, error = {}, None
        if method == 'thread/list':
            rows = []
            for chat in chats.values():
                if chat['id'] == state.get('unlisted_parent'):
                    chat = dict(chat, parentThreadId=None)
                if chat['archived'] != params.get('archived', False):
                    continue
                if 'attachedToThreadId' in params:
                    if state.get('unsupported'):
                        rows.append(chat)
                    elif chat.get('attachedToThreadId') == params['attachedToThreadId']:
                        rows.append(chat)
                elif 'parentThreadId' in params:
                    if chat.get('parentThreadId') == params['parentThreadId']:
                        rows.append(chat)
                elif not chat.get('attachedToThreadId'):
                    rows.append(chat)
            limit = min(2, params.get('limit', 100))
            start = int(params.get('cursor') or 0)
            result = {'data': rows[start:start + limit],
                      'nextCursor': str(start + limit) if start + limit < len(rows) else None}
        elif method == 'thread/read':
            if state.get('writer_on_read') == tid:
                error = f'thread {tid} already has an active writer'
            elif tid in chats:
                chat = chats[tid]
                result = {'thread': {**chat, 'updatedAt': chat.get('readUpdatedAt', chat['updatedAt'])}}
            elif state.get('unverified') == tid:
                error = 'injected readback failure'
            else:
                error = f'thread not loaded: {tid}'
        elif method == 'thread/archive':
            state.setdefault('archive_requests', []).append(tid)
            if state.get('reject_archive') == tid:
                error = 'injected archive failure'
            elif (state.get('writer_on_archive') == tid
                  or tid in state.get('shared', {}).get('loaded', {})):
                error = f'thread {tid} already has an active writer'
            elif state.get('unverified_archive') != tid:
                chats[tid]['archived'] = True
            save_state(store, state)
        elif method == 'thread/delete':
            if state.get('writer_on_delete') == tid:
                error = f'thread {tid} already has an active writer'
                if 'writer_load' in state:
                    state['shared'] = state.pop('writer_load')
                    del state['writer_on_delete']
                    save_state(store, state)
            elif state.get('fail') == tid:
                error = 'injected delete failure'
            else:
                assert tid in chats
                assert not any(t.get('attachedToThreadId') == tid for t in chats.values())
                assert not any(t.get('parentThreadId') == tid for t in chats.values())
                assert Path(state['worktree']).is_dir(), 'Git cleanup ran before Codex deletion'
                state['deleted'].append(tid)
                if state.get('delete_rollouts'):
                    (store.parent / 'sessions' / f'rollout-writer-{tid}.jsonl').unlink()
                if tid == state.get('unlisted_parent'):
                    (store.parent / 'archived_sessions' / f'rollout-{tid}.jsonl').unlink()
                del chats[tid]
                save_state(store, state)
        elif method != 'initialize':
            error = f'unsupported: {method}'
        reply = {'id': request['id']}
        if error:
            reply['error'] = {'code': -32600, 'message': error}
        else:
            reply['result'] = result
        print(json.dumps(reply), flush=True)


def fake_terminal():
    home = Path(os.environ['CODEX_HOME'])

    def terminate(_signal, _frame):
        (home / 'terminal-closing').touch()
        time.sleep(0.8)
        raise SystemExit(0)

    signal.signal(signal.SIGTERM, terminate)
    (home / 'terminal-pid').write_text(str(os.getpid()))
    print('DISPOSABLE CODING TERMINAL', flush=True)
    while True:
        signal.pause()


def setup(root, env):
    main, worktree = root / 'project', root / 'project' / '.worktrees' / 'feature'
    main.mkdir()

    def git(*args, cwd=main):
        return subprocess.check_output(['git', '-C', str(cwd), *args], env=env, text=True).strip()

    git('init', '-qb', 'main')
    git('config', 'user.name', 'Test')
    git('config', 'user.email', 'test@example.invalid')
    (main / '.gitignore').write_text('ignored.txt\n/.tmp/\n/.worktrees/\n')
    (main / 'tracked.txt').write_text('main\n')
    git('add', '.')
    git('commit', '-qm', 'Base')
    git('branch', 'unrelated')
    git('worktree', 'add', '-qb', 'feature', str(worktree))
    git('commit', '--allow-empty', '-qm', 'Unmerged feature', cwd=worktree)
    (worktree / 'tracked.txt').write_text('staged\n')
    git('add', 'tracked.txt', cwd=worktree)
    (worktree / 'tracked.txt').write_text('modified\n')
    (worktree / 'untracked.txt').write_text('untracked\n')
    (worktree / 'ignored.txt').write_text('ignored\n')
    return main, worktree, git


def confirm(t):
    t.expect('>[ Cancel ]')
    t.send(b'\tfeature')
    t.send(b'\t\t')
    t.expect('>[ Discard worktree ]')
    t.send(b'\r\r')


def verify_git(main, worktree, git):
    assert not worktree.exists()
    assert str(worktree) not in git('worktree', 'list', '--porcelain')
    assert git('branch', '--format=%(refname:short)').splitlines() == ['main', 'unrelated']
    assert (main / 'tracked.txt').read_text() == 'main\n'
    assert git('log', '-1', '--format=%s') == 'Base'


def check_local_terminals(root, binary):
    root.mkdir()
    env = {**os.environ, 'XDG_STATE_HOME': str(root / 'state'),
           'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1'}
    env.pop('TRACR_DEV_CONTROL', None)
    _, worktree, git = setup(root, env)
    home = root / 'codex'
    home.mkdir()
    fixture_daemon(home)
    store = home / 'threads.json'
    tid = str(UUID(int=1))
    title = 'Feature with an open terminal'
    chat = dict(id=tid, cwd=str(worktree), name=title, preview=title, createdAt=1, updatedAt=1,
                archived=False, status={'type': 'notLoaded'}, source='cli', canAcceptDirectInput=True)
    state = dict(chats={tid: chat}, deleted=[], worktree=str(worktree))
    store.write_text(json.dumps(state))
    t = Terminal([binary, '--codex-home', str(home), '--codex-bin', str(Path(__file__).resolve()),
                  str(worktree)], env)
    try:
        t.expect(title)
        t.inspect('ID: ' + tid)
        t.send(b'\r')
        t.expect('DISPOSABLE CODING TERMINAL')
        pid = int((home / 'terminal-pid').read_text())
        t.send(b'\x02')
        t.expect_focus('Sessions')
        open_discard(t)
        t.expect('1 terminal in Tracr')
        t.expect(title)
        t.expect('Close listed terminals…')
        t.resize(16, 40)
        t.expect('[ Close… ]')
        t.send(b'\x1b[Z\r')
        t.expect('Close 1 terminal?')
        t.expect('Running work in these terminals will')
        t.expect('>[ Cancel ]')
        t.send(b'\r')
        t.expect('1 terminal in Tracr')
        assert not (home / 'terminal-closing').exists()
        os.kill(pid, 0)
        t.resize(40, 120)
        t.send(b'\x1b[Z\r')
        t.expect('Running work in these terminals will stop.')
        t.send(b'\t')
        t.expect('>[ Close terminals ]')
        assert not (home / 'terminal-closing').exists()

        state['shared'] = {'loaded': {tid: {'type': 'idle'}}}
        store.write_text(json.dumps(state))
        t.send(b'\r')
        t.expect('Closing 1 terminal…')
        t.wait(lambda: (home / 'terminal-closing').exists())
        assert 'Type the branch name' not in t.text()
        t.expect('Codex still has these conversations loaded')
        t.expect(title + ' · Idle')
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            pass
        else:
            raise AssertionError('Terminal was still running after Codex readiness was checked')
        assert worktree.exists() and git('rev-parse', 'feature').strip()
        assert json.loads(store.read_text())['deleted'] == []

        state.pop('shared')
        store.write_text(json.dumps(state))
        t.send(b'\t')
        t.expect('>[ Retry ]')
        t.send(b'\r')
        t.expect('Type the branch name')
        assert worktree.exists() and json.loads(store.read_text())['deleted'] == []
        t.send(b'\x1b')
        t.wait(lambda: 'Type the branch name' not in t.text())
        t.finish()
    finally:
        t.close()


def check_writer_recovery(root, binary, scenario):
    root.mkdir()
    env = {**os.environ, 'XDG_STATE_HOME': str(root / 'state'), 'TMPDIR': str(root),
           'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1'}
    env.pop('TRACR_DEV_CONTROL', None)
    main, worktree, git = setup(root, env)
    home = root / 'codex'
    home.mkdir()
    store = home / 'threads.json'
    sessions = home / 'sessions'
    sessions.mkdir()
    first, blocked = (str(UUID(int=n)) for n in (31, 32))
    chats = {}
    for n, tid in enumerate((first, blocked), 31):
        rollout = sessions / f'rollout-writer-{tid}.jsonl'
        rollout.write_text(json.dumps({'type': 'session_meta', 'payload': {'id': tid}}) + '\n'
                           + json.dumps({'type': 'turn_context', 'payload': {
                               'active_permission_profile': None}}) + '\n')
        chats[tid] = dict(id=tid, cwd=str(worktree), name=f'Conversation {n}',
                          createdAt=n, updatedAt=n, archived=False,
                          status={'type': 'notLoaded'}, source='cli', path=str(rollout))
    state = dict(chats=chats, deleted=[], worktree=str(worktree),
                 writer_on_delete=blocked, delete_rollouts=True)
    if scenario == 'release':
        state['writer_load'] = {'loaded': {blocked: {'type': 'idle'}}, 'attached': True}
    save_state(store, state)

    def retry():
        t.send(b'\t')
        t.expect('>[ Retry ]')
        t.send(b'\r')

    def still_paused():
        assert worktree.is_dir()
        assert git('branch', '--list', 'feature')
        assert json.loads(store.read_text())['deleted'] == [first]

    def launch(folder=worktree):
        return Terminal([binary, '--codex-home', str(home), '--codex-bin',
                         str(Path(__file__).resolve()), str(folder)], env, start_tab='Sessions')

    def expect_tip_review(before, after):
        t.expect('Type the branch name')
        t.expect('The branch tip changed.')
        t.expect('Previous commit ' + before)
        t.expect('Current commit ' + after)
        t.send(b'\x1b[6~')
        t.expect('1 Codex conversations remaining')
        t.expect('>[ Cancel ]')
        still_paused()
        assert journal.read_bytes() == original_journal

    journal = root / 'state' / 'tracr' / 'worktree-discard' / 'current.json'
    t = launch()
    try:
        expect_selected_worktree(t, 'feature *')
        t.expect_focus('Sessions')
        t.expect_action('Discard worktree')
        open_discard(t)
        t.expect('2 Codex conversations remaining')
        confirm(t)
        t.expect('Codex reports an active writer')
        t.expect('1 conversation deletions verified')
        t.expect('Conversation 32')
        t.expect('Copy message')
        t.expect('>[ Cancel ]')
        still_paused()

        if scenario == 'release':
            def release():
                t.send(b'\t\t')
                t.expect('>[ Release idle conversations ]')
                t.send(b'\r')

            release()
            t.expect('Still loaded. Close any Codex client')
            still_paused()
            saved = json.loads(store.read_text())
            saved['shared']['attached'] = False
            save_state(store, saved)
            release()
            t.expect('Choose Retry to continue discard')
            assert (home / 'release.log').read_text().splitlines() == [
                'thread/resume', 'thread/unsubscribe',
            ] * 2
            still_paused()
        else:
            assert 'Release idle conversations' not in t.text()
            retry()
            t.expect('>[ Cancel ]')
            t.expect('Codex reports an active writer')
            still_paused()
            saved = json.loads(store.read_text())
            del saved['writer_on_delete']
            save_state(store, saved)
            if scenario == 'changed':
                (worktree / 'new-file.txt').write_text('Created while discard was paused.\n')
            elif scenario == 'tip':
                original_journal = journal.read_bytes()
                original_tip = git('rev-parse', 'feature')
                git('commit', '--allow-empty', '--only', '-qm', 'New tip during discard', cwd=worktree)
                refreshed_tip = git('rev-parse', 'feature')

        retry()
        if scenario == 'changed':
            t.expect('Type the branch name')
            t.expect('changed.')
            still_paused()
            confirm(t)
        elif scenario == 'tip':
            expect_tip_review(original_tip, refreshed_tip)
            t.send(b'\x1b')
            t.wait(lambda: 'Type the branch name' not in t.text())
            t.finish()
            t.close()

            other = worktree.with_name('unrelated')
            git('worktree', 'add', '-q', str(other), 'unrelated')
            t = launch(other)
            t.expect('Unfinished discard')
            expect_selected_worktree(t, 'unrelated')
            t.expect_focus('Sessions')
            t.expect_action('Discard worktree', False)
            t.action('Review unfinished discard')
            expect_tip_review(original_tip, refreshed_tip)
            t.send(b'\x1b')
            t.wait(lambda: 'Type the branch name' not in t.text())
            t.finish()
            t.close()
            git('worktree', 'remove', str(other))

            # Both recovery entry points should reopen the journal at the new tip.
            t = launch()
            t.expect('Unfinished discard')
            expect_selected_worktree(t, 'feature *')
            t.expect_focus('Sessions')
            t.expect_action('Discard worktree')
            open_discard(t)
            expect_tip_review(original_tip, refreshed_tip)
            t.send(b'\x1b')
            t.wait(lambda: 'Type the branch name' not in t.text())

            git('switch', '-qc', 'different', cwd=worktree)
            t.action('Review unfinished discard')
            t.expect('The worktree has switched branches.')
            assert journal.read_bytes() == original_journal
            still_paused()
            t.send(b'\x1b')
            t.wait(lambda: 'The worktree has switched branches.' not in t.text())
            git('switch', '-q', 'feature', cwd=worktree)
            git('branch', '-d', 'different', cwd=worktree)

            original_directory = worktree.with_name('original')
            worktree.rename(original_directory)
            worktree.mkdir()
            for item in original_directory.iterdir():
                item.rename(worktree / item.name)
            t.action('Review unfinished discard')
            t.expect('The worktree directory or Git metadata was replaced.')
            assert journal.read_bytes() == original_journal
            still_paused()
            t.send(b'\x1b')
            t.wait(lambda: 'The worktree directory or Git metadata was replaced.' not in t.text())
            for item in worktree.iterdir():
                item.rename(original_directory / item.name)
            worktree.rmdir()
            original_directory.rename(worktree)

            t.action('Review unfinished discard')
            expect_tip_review(original_tip, refreshed_tip)
            git('commit', '--allow-empty', '--only', '-qm', 'New tip during review', cwd=worktree)
            last_tip = git('rev-parse', 'feature')
            confirm(t)
            expect_tip_review(refreshed_tip, last_tip)
            confirm(t)
        t.expect('Worktree, local branch, and conversations discarded')
        assert json.loads(store.read_text())['deleted'] == [first, blocked]
        verify_git(main, worktree, git)
        assert json.loads(journal.read_bytes())['phase'] == 'Complete'
        if scenario == 'tip':
            t.expect_action('Review unfinished discard', False)
        t.finish()
    except Exception as error:
        raise AssertionError(t.text()) from error
    finally:
        t.close()


def check_fake(root, binary):
    env = {**os.environ, 'XDG_STATE_HOME': str(root / 'state'),
           'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1'}
    env.pop('TRACR_DEV_CONTROL', None)
    main, worktree, git = setup(root, env)
    home = root / 'codex'
    home.mkdir()
    store = home / 'threads.json'
    child = worktree / 'subfolder'
    child.mkdir()

    def chat(n, folder, title, *, archived=False, **metadata):
        tid = str(UUID(int=n))
        return tid, dict(id=tid, cwd=str(folder), name=title, preview=title,
                         createdAt=n, updatedAt=n, archived=archived,
                         status={'type': 'notLoaded'}, source='cli', **metadata)

    parent = chat(1, worktree, 'Feature conversation')
    side = chat(2, child, 'Saved side chat', attachedToThreadId=parent[0])
    spawned = chat(3, child, 'Archived child', archived=True, parentThreadId=parent[0])
    unrelated = chat(4, main, 'Unrelated conversation')
    extra = chat(5, main, 'Unrelated paginated conversation')
    state = dict(chats=dict([parent, side, spawned, unrelated, extra]), deleted=[],
                 worktree=str(worktree), fail=spawned[0], unlisted_parent=spawned[0])
    archived_dir = home / 'archived_sessions'
    archived_dir.mkdir()
    (archived_dir / f'rollout-{spawned[0]}.jsonl').write_text(json.dumps({
        'type': 'session_meta', 'payload': {'id': spawned[0], 'parent_thread_id': parent[0]}
    }) + '\n')
    store.write_text(json.dumps(state))

    def launch(folder):
        return Terminal([binary, '--codex-home', str(home), '--codex-bin',
                         str(Path(__file__).resolve()), str(folder)], env, start_tab='Sessions')

    def dialog_text(title='Discard worktree'):
        # Read only the modal so a wrapped message excludes the tree behind it.
        t.text()
        height, width = t.dimensions
        lines = [''.join(t.cells.get((y, x), ' ') for x in range(width)) for y in range(height)]
        for top, line in enumerate(lines):
            left = line.find(f'╭ {title} ')
            right = line.find('╮', left + 1)
            if left >= 0 and right > left:
                body = []
                for line in lines[top + 1:]:
                    if line[left] != '│':
                        break
                    body.append(line[left + 1:right].strip())
                return ' '.join(' '.join(body).split())
        return ''

    t = launch(worktree)
    try:
        expect_selected_worktree(t, 'feature *')
        t.expect_focus('Sessions')
        t.expect_action('Discard worktree')
        for scenario, change, expected in [
            ('unsupported', {'unsupported': True}, 'did not honor the side chat filter'),
            ('outside', {'cwd': str(main)}, 'outside this worktree'),
            ('busy', {'status': {'type': 'idle'}}, 'Saved side chat · Idle'),
        ]:
            incident = json.loads(store.read_text())
            if scenario == 'unsupported':
                incident.update(change)
            elif scenario == 'outside':
                incident['chats'][spawned[0]].update(change)
            else:
                incident['chats'][side[0]].update(change)
            store.write_text(json.dumps(incident))
            open_discard(t)
            t.wait(lambda: expected in dialog_text())
            t.send(b'\x1b')
            t.wait(lambda: expected not in dialog_text())
            store.write_text(json.dumps(state))

        # A standalone view can report idle without a verified shared runtime.
        incident = json.loads(store.read_text())
        incident['chats'][parent[0]]['status'] = {'type': 'idle'}
        store.write_text(json.dumps(incident))
        open_discard(t)
        t.expect('No loaded conversation can be released from Tracr right now.')
        t.expect('The shared Codex server could not confirm that this conversation is idle.')
        assert '[ Release idle conversations ]' not in t.text()
        t.send(b'\x1b')
        t.wait(lambda: 'No loaded conversation' not in t.text())
        store.write_text(json.dumps(state))

        sessions = home / 'sessions'
        sessions.mkdir()
        metadata = sessions / 'release-fixture.jsonl'
        metadata.write_text(json.dumps({'type': 'session_meta', 'payload': {'id': parent[0]}}) + '\n'
                            + json.dumps({'type': 'turn_context', 'payload': {'active_permission_profile': None}}) + '\n')
        state['chats'][parent[0]]['path'] = str(metadata)
        idle = {'type': 'idle'}
        running = {'type': 'active', 'activeFlags': []}
        waiting = {'type': 'active', 'activeFlags': ['waitingOnUserInput']}
        release_log = home / 'release.log'

        def shared(loaded, **flags):
            store.write_text(json.dumps({**state, 'shared': {'loaded': loaded, **flags}}))

        def retry():
            t.send(b'\t')
            t.expect('>[ Retry ]')
            t.send(b'\r')
            t.expect('>[ Cancel ]')

        def release():
            t.send(b'\t\t')
            t.expect('>[ Release idle conversations ]')
            t.send(b'\r')

        blank_id = '01a00000-0000-7000-8000-000000000099'
        blank = dict(state['chats'][parent[0]], id=blank_id, name=None, preview='', path=None)
        shared({blank_id: idle}, unsaved={blank_id: blank})
        t.workspace_tab('Projects')
        t.expect('Idle · Unsaved Codex conversation')
        t.workspace_tab('Sessions')
        open_discard(t)
        t.expect('Unsaved Codex conversation · Idle')
        t.expect('This unsaved conversation must unload before discard can continue.')
        assert 'Finish active turns' not in t.text()
        assert '[ Release idle conversations ]' not in t.text()
        shared({blank_id: running}, unsaved={blank_id: blank})
        retry()
        t.expect('Unsaved Codex conversation · Running')
        t.expect('Finish active turns')
        shared({})
        retry()
        t.expect('Type the branch name')
        t.send(b'\x1b')
        t.wait(lambda: 'Type the branch name' not in t.text()
               and 'Unsaved Codex conversation' not in t.text())

        shared({parent[0]: running, side[0]: waiting, spawned[0]: idle})
        open_discard(t)
        t.expect('Feature conversation · Running')
        assert '[ Release idle conversations ]' not in t.text()
        t.send(b'\x1b[6~')
        t.expect('Saved side chat · Input')
        t.send(b'\x1b[6~')
        t.expect('Archived child · Idle · Archived')
        t.expect('Tracr can release only unarchived conversations.')
        assert not release_log.exists()
        t.send(b'\x1b[Z')
        t.expect('>[ Retry ]')  # Release is disabled for all three blockers.
        t.send(b'\t')
        t.expect('>[ Cancel ]')
        shared({})
        retry()
        t.expect('Type the branch name')
        t.send(b'\x1b')
        t.wait(lambda: 'Type the branch name' not in t.text())
        shared({parent[0]: idle}, terminals=[{'processId': 'p1', 'itemId': 'i1', 'command': 'probe', 'cwd': str(worktree)}])
        open_discard(t)
        t.expect('Feature conversation · Idle')
        assert not release_log.exists()
        release()
        t.expect('Background terminals are still running')
        assert not release_log.exists()

        shared({parent[0]: idle}, attached=True)
        retry()
        t.expect('Feature conversation · Idle')
        release()
        t.expect('Still loaded. Close any Codex client')
        assert release_log.read_text().splitlines() == ['thread/resume', 'thread/unsubscribe']
        shared({parent[0]: idle})
        retry()
        t.expect('Feature conversation · Idle')
        release()
        t.expect('Type the branch name')
        assert release_log.read_text().splitlines() == ['thread/resume', 'thread/unsubscribe'] * 2
        assert worktree.exists() and not json.loads(store.read_text())['deleted']

        # Reattachment after review invalidates confirmation before any deletion.
        shared({parent[0]: running})
        confirm(t)
        t.expect('Feature conversation · Running')
        assert worktree.exists() and not json.loads(store.read_text())['deleted']
        t.send(b'\x1b')
        t.wait(lambda: 'Codex still has these conversations loaded.' not in t.text())
        store.write_text(json.dumps(state))

        bare = worktree / '.tmp/real3/paginated/codex/.tmp/git-fixture'
        bare.mkdir(parents=True)
        git('init', '--bare', '-qb', 'main', cwd=bare)
        (bare / 'config').unlink()
        # Match the config-free bare repository that triggered the original block.
        assert git('rev-parse', '--is-bare-repository', cwd=bare) == 'true'
        nested = worktree / 'nested'
        nested.mkdir()
        git('init', '-qb', 'main', cwd=nested)
        git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
            'commit', '--allow-empty', '-qm', 'Nested history', cwd=nested)

        def expect_blocked(message):
            open_discard(t)
            t.wait(lambda: message in dialog_text())
            t.send(b'\x1b')
            t.wait(lambda: message not in dialog_text())
            assert not json.loads(store.read_text())['deleted']

        linked = root / 'nested-linked'
        git('worktree', 'add', '-qb', 'linked', str(linked), cwd=nested)
        expect_blocked('Repository has linked worktrees')
        assert linked.is_dir()
        git('worktree', 'remove', str(linked), cwd=nested)

        external = root / 'external'
        external.mkdir()
        git('init', '--bare', '-qb', 'main', cwd=external)
        alternates = nested / '.git/objects/info/alternates'
        alternates.write_text(str(external / 'objects') + '\n')
        expect_blocked('Shared or alternate Git storage')
        alternates.unlink()

        storage_link = nested / '.git/objects/info/storage-link'
        storage_link.symlink_to(external / 'objects')
        expect_blocked('points outside the repository')
        storage_link.unlink()

        hook = nested / 'local-hook'
        hook.write_text('# Local test hook\n')
        (nested / '.git/hooks/local-hook').symlink_to('../../local-hook')

        linked_inside = worktree / 'linked-inside'
        git('worktree', 'add', '-qb', 'linked-inside', str(linked_inside), cwd=nested)
        expect_blocked('Linked checkout or external Git metadata')
        git('worktree', 'remove', str(linked_inside), cwd=nested)

        git('update-index', '--add', '--cacheinfo', f'160000,{git("rev-parse", "HEAD", cwd=nested)},submodule',
            cwd=nested)
        expect_blocked('Repository contains submodules')
        git('update-index', '--force-remove', 'submodule', cwd=nested)

        t.resize(40, 120)
        open_discard(t)
        t.expect('Nested repositories and their Git history will be permanently deleted')
        t.expect('Bare repository .tmp/real3/paginated/codex/.tmp/git-fixture')
        t.expect('Repository nested')
        t.expect('Staged and modified')
        t.expect('Untracked')
        t.send(b'\x1b[6~')
        t.expect('Ignored')
        t.expect('3 Codex conversations remaining')
        t.send(b'\x1b[6~')
        t.expect('Saved side chat')
        t.expect('Archived child [archived]')
        for rows, cols in [(40, 120), (24, 80), (20, 60), (16, 40)]:
            t.resize(rows, cols)
            t.expect('Type the branch name')
            t.expect('>[ Cancel ]')
        t.resize(9, 30)
        t.expect('Enlarge terminal')
        t.send(b'\x1b')
        t.resize(40, 120)
        t.wait(lambda: 'Type the branch name' not in t.text())
        t.expect_focus('Sessions')
        assert worktree.exists() and not json.loads(store.read_text())['deleted']
        assert (bare / 'HEAD').is_file() and (nested / '.git').is_dir()

        open_discard(t)
        t.expect('Type the branch name')
        t.send(b'\x1b[6~\x1b[6~')
        t.expect('3 Codex conversations remaining')
        changed = json.loads(store.read_text())
        changed['chats'][spawned[0]]['parentThreadId'] = unrelated[0]
        save_state(store, changed)
        confirm(t)
        t.wait(lambda: 'parent_thread_id conflicts' in dialog_text('Discard stopped'))
        assert worktree.exists() and not json.loads(store.read_text())['deleted']
        t.send(b'\x1b')
        t.wait(lambda: 'Discard stopped' not in t.text())
        save_state(store, state)

        open_discard(t)
        t.expect('Type the branch name')
        git('symbolic-ref', 'HEAD', 'refs/heads/changed-after-review', cwd=bare)
        confirm(t)
        t.expect('reviewed worktree or its conversations changed')
        assert worktree.exists() and not json.loads(store.read_text())['deleted']
        t.send(b'\x1b')
        t.wait(lambda: 'Discard stopped' not in t.text())

        open_discard(t)
        t.expect('Type the branch name')
        t.send(b'\x1b[6~\x1b[6~')
        t.expect('3 Codex conversations remaining')
        confirm(t)
        t.expect('injected delete failure')
        t.expect('1 conversation deletions verified')
        assert worktree.exists() and json.loads(store.read_text())['deleted'] == [side[0]]
        t.send(b'\x1b')
        t.wait(lambda: 'Discard stopped' not in t.text())
        t.finish()
    except Exception as error:
        raise AssertionError(t.text()) from error
    finally:
        t.close()


    state = json.loads(store.read_text())
    state.pop('fail')
    store.write_text(json.dumps(state))
    t = launch(worktree)
    try:
        t.expect('Unfinished discard')
        t.action('Review unfinished discard')
        t.expect('Type the branch name')
        t.send(b'\x1b[6~\x1b[6~')
        t.expect('2 Codex conversations remaining')
        confirm(t)
        t.expect('Worktree, local branch, and conversations discarded')
        t.expect_action('Discard worktree', False)
        t.finish()
    finally:
        t.close()
    verify_git(main, worktree, git)
    assert (external / 'objects').is_dir()
    state = json.loads(store.read_text())
    assert state['deleted'] == [side[0], spawned[0], parent[0]]
    assert state['chats'] == dict([unrelated, extra])

    # Simulate a restart just after worktree removal, with the branch moved by
    # another checkout before the branch-deletion step.
    journal = root / 'state' / 'tracr' / 'worktree-discard' / 'current.json'
    record = json.loads(journal.read_text())
    record['phase'] = 'RemovingWorktree'
    record['approved']['checkout'].pop('nested_repositories')
    journal.write_text(json.dumps(record))
    git('branch', 'feature', 'HEAD')
    # Keep the restart focused on the recovery report when Git discovery finishes.
    (main / '.aiproj').mkdir(exist_ok=True)
    (main / '.aiproj' / 'project').write_text('version = 1\n')
    t = launch(main)
    try:
        t.expect('Unfinished discard')
        t.action('Review unfinished discard')
        t.expect('local branch changed after worktree removal')
        t.send(b'\x1b')
        t.wait(lambda: 'local branch changed after worktree removal' not in t.text())
        t.finish()
    finally:
        t.close()
    assert git('rev-parse', 'feature') == git('rev-parse', 'main')


def check_selected_sessions(root, binary):
    root.mkdir()
    env = {**os.environ, 'XDG_STATE_HOME': str(root / 'state'),
           'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1'}
    env.pop('TRACR_DEV_CONTROL', None)
    main, worktree, git = setup(root, env)
    before = git('status', '--porcelain', '--ignored', cwd=worktree)
    branch = git('rev-parse', 'feature')
    home, other_home = root / 'codex', root / 'other-codex'
    home.mkdir()
    fixture_daemon(home)
    other_home.mkdir()
    store, other_store = home / 'threads.json', other_home / 'threads.json'

    def chat(n, title, **fields):
        tid = str(UUID(int=n))
        return dict(id=tid, cwd=str(worktree), name=title, preview=title,
                    createdAt=n, updatedAt=n, source='cli',
                    **{'archived': False, 'status': {'type': 'notLoaded'}, **fields})

    selected = chat(8, 'Selected conversation', canAcceptDirectInput=True)
    parent = chat(7, 'Parent conversation')
    child = chat(6, 'Side chat', attachedToThreadId=parent['id'])
    archived = chat(9, 'Archived conversation', archived=True, readUpdatedAt=8)
    uncertain = chat(5, 'Uncertain deletion')
    tid = selected['id']
    other = {**selected, 'cwd': str(main), 'name': 'Same ID in another Codex home'}
    state = dict(chats={c['id']: c for c in [selected, parent, child, archived, uncertain]},
                 deleted=[], worktree=str(worktree))
    other_state = dict(chats={tid: other}, deleted=[], worktree=str(worktree))
    save_state(store, state)
    save_state(other_store, other_state)
    fake_codex = str(Path(__file__).resolve())
    t = Terminal([binary, '--codex-home', str(home), '--codex-home', str(other_home),
                  '--codex-bin', fake_codex, str(worktree)], env,
                 start_tab=None, keep_project_prompt=True)

    def review():
        t.expect('Permanently delete this Codex session?')
        t.expect('>[ Cancel ]')

    def confirm_session():
        t.send(b'\t')
        t.expect('>[ Delete session ]')
        t.send(b'\r\r')

    def deleted():
        return json.loads(store.read_text())['deleted']

    def inspect_matching(title, conversation):
        # Sessions also lists the main checkout, so select the exact row
        # rather than depending on its position among repository results.
        t.send(b'\x15' + title.encode() + b'\t\t')
        t.expect(title)
        t.inspect('ID: ' + conversation['id'])

    try:
        t.expect('Create agent project?')
        t.send(b'\x1b')
        t.wait(lambda: 'Create agent project?' not in t.text())
        t.expect_focus('Sessions')
        t.expect('Selected conversation')
        inspect_matching('Selected conversation', selected)
        t.expect_action('Delete session')
        t.send(b'\x1b[3;2~')
        review()
        t.expect('Selected conversation')
        t.send(b'\r')
        t.wait(lambda: 'Permanently delete this Codex session?' not in t.text())
        assert deleted() == []

        t.action('Delete session')
        review()
        selected['updatedAt'] += 1
        save_state(store, state)
        confirm_session()
        t.expect('The reviewed session changed')
        assert deleted() == []
        t.send(b'\x1b')
        t.wait(lambda: 'Session deletion stopped' not in t.text())

        t.inspect('ID: ' + selected['id'])
        t.send(b'\r')
        t.expect('DISPOSABLE CODING TERMINAL')
        t.send(b'\x02')
        t.expect_focus('Sessions')
        t.action('Archive session')
        t.expect('terminal before archiving.')
        assert not json.loads(store.read_text()).get('archive_requests')
        t.send(b'\x1b')
        t.wait(lambda: 'terminal before archiving.' not in t.text())
        t.send(b'\x1b[B\x1b[3;2~')
        t.expect('1 terminal in Tracr')

        sessions = home / 'sessions'
        sessions.mkdir()
        metadata = sessions / 'release-fixture.jsonl'
        metadata.write_text(json.dumps({'type': 'session_meta', 'payload': {'id': tid}}) + '\n'
                            + json.dumps({'type': 'turn_context', 'payload': {'active_permission_profile': None}}) + '\n')
        selected['path'] = str(metadata)
        state['shared'] = {'loaded': {tid: {'type': 'idle'}}}
        save_state(store, state)
        t.send(b'\x1b[Z\r')
        t.expect('Close 1 terminal?')
        t.send(b'\t\r')
        t.expect('Selected conversation · Idle')
        t.send(b'\t\t')
        t.expect('>[ Release idle conversations ]')
        t.send(b'\r')
        review()
        assert (home / 'release.log').read_text().splitlines() == ['thread/resume', 'thread/unsubscribe']
        assert deleted() == []

        confirm_session()
        t.expect('Codex session deleted.')
        assert deleted() == [tid]
        assert json.loads(other_store.read_text()) == other_state

        inspect_matching('Parent conversation', parent)
        t.send(b'\x1b[3;2~')
        t.expect('This session has a side chat.')
        assert deleted() == [tid]
        t.send(b'\x1b')
        t.wait(lambda: 'This session has a side chat.' not in t.text())

        t.action('Show archived sessions')
        inspect_matching('Archived conversation', archived)
        t.send(b'\x1b[3;2~')
        review()
        t.expect('Status Archived')
        confirm_session()
        t.wait(lambda: 'Delete session' not in t.text() and 'No matching sessions' in t.text())
        assert deleted() == [tid, archived['id']]

        inspect_matching('Uncertain deletion', uncertain)
        incident = json.loads(store.read_text())
        incident['unverified'] = uncertain['id']
        save_state(store, incident)
        t.send(b'\x1b[3;2~')
        review()
        confirm_session()
        t.expect('Codex deletion could not be verified.')
        assert deleted() == [tid, archived['id'], uncertain['id']]
        assert set(json.loads(store.read_text())['chats']) == {parent['id'], child['id']}
        assert git('status', '--porcelain', '--ignored', cwd=worktree) == before
        assert git('rev-parse', 'feature') == branch
        assert str(worktree) in git('worktree', 'list', '--porcelain')
        t.send(b'\x1b')
        t.wait(lambda: 'Session deletion stopped' not in t.text())
        t.finish()
    finally:
        t.close()


def check_archive(root, binary):
    root.mkdir()
    home, other_home, folder = (root / name for name in ('codex', 'other-codex', 'project'))
    for path in (home, other_home, folder):
        path.mkdir()
    # Give the fixture its own non-Git project boundary even when scratch
    # storage lives beneath an initialized agent project.
    (folder / '.aiproj').mkdir()
    (folder / '.aiproj' / 'project').write_text('version = 1\n')
    store, other_store = home / 'threads.json', other_home / 'threads.json'

    def chat(n, title, status='notLoaded'):
        return dict(id=str(UUID(int=n)), cwd=str(folder), name=title, preview=title,
                    createdAt=n, updatedAt=n, source='cli', archived=False,
                    status={'type': status, 'activeFlags': []})

    first = chat(5, 'Archive from actions')
    second = chat(4, 'Second archive')
    busy = chat(3, 'Busy conversation', status='active')
    rejected = chat(2, 'Rejected archive')
    unverified = chat(1, 'Unverified archive')
    state = dict(chats={c['id']: c for c in (first, second, busy, rejected, unverified)},
                 deleted=[], reject_archive=rejected['id'], unverified_archive=unverified['id'])
    other_state = dict(chats={first['id']: {**first, 'cwd': str(other_home)}}, deleted=[])
    save_state(store, state)
    save_state(other_store, other_state)
    env = {**os.environ, 'XDG_STATE_HOME': str(root / 'state'), 'TMPDIR': str(root),
           'GIT_CEILING_DIRECTORIES': str(root)}
    env.pop('TRACR_DEV_CONTROL', None)
    fake_codex = str(Path(__file__).resolve())
    t = Terminal([binary, '--codex-home', str(home), '--codex-home', str(other_home),
                  '--codex-bin', fake_codex, str(folder)], env)

    def archive_requests(*chats):
        saved = json.loads(store.read_text())
        assert saved.get('archive_requests', []) == [c['id'] for c in chats]
        assert saved['deleted'] == []
        assert json.loads(other_store.read_text()) == other_state
        return saved['chats']

    def check_archive_disabled(reason):
        t.send(b'?')
        t.expect('Actions & shortcuts')
        t.send(b'Archive session')
        t.expect(reason)
        t.send(b'\r')
        t.expect(reason)
        t.send(b'?')
        t.wait(lambda: 'Actions & shortcuts' not in t.text())

    def inspect_archive_row(conversation):
        t.send(b'\x15' + conversation['name'].encode() + b'\t\t')
        t.expect(conversation['name'])
        t.inspect('ID: ' + conversation['id'])

    try:
        t.expect(first['name'])
        inspect_archive_row(first)
        t.action('Archive session')
        t.expect('Codex session archived.')
        t.expect('No matching sessions')
        inspect_archive_row(second)
        assert archive_requests(first)[first['id']]['archived']

        t.action('Show archived sessions')
        t.action('Archive session')
        t.wait(lambda: '[archived] ' + second['name'] in t.text())
        inspect_archive_row(second)
        check_archive_disabled('This session is already archived.')
        assert archive_requests(first, second)[second['id']]['archived']

        t.action('Hide archived sessions')
        inspect_archive_row(busy)
        t.action('Archive session')
        t.expect('Finish the active turn in Codex')
        archive_requests(first, second)
        t.send(b'\x1b')
        t.wait(lambda: 'Finish the active turn in Codex' not in t.text())

        inspect_archive_row(rejected)
        t.action('Archive session')
        t.expect('injected archive failure')
        t.expect('Copy message')
        assert not archive_requests(first, second, rejected)[rejected['id']]['archived']
        t.send(b'\x1b')
        t.wait(lambda: 'injected archive failure' not in t.text())

        inspect_archive_row(unverified)
        t.action('Archive session')
        t.expect('Codex archive could not be verified.')
        assert not archive_requests(first, second, rejected, unverified)[unverified['id']]['archived']
        # The original request may have succeeded despite unverified readback.
        # Retry checks Codex again before sending another archive RPC.
        saved = json.loads(store.read_text())
        saved['chats'][unverified['id']]['archived'] = True
        save_state(store, saved)
        t.send(b'\t\r')
        t.expect('Codex session archived.')
        archive_requests(first, second, rejected, unverified)
        t.send(b'\x15')
        t.action('Refresh sessions')
        t.action('Show archived sessions')
        t.wait(lambda: '[archived] ' + first['name'] in t.text()
               and '[archived] ' + second['name'] in t.text())
        t.finish()
    finally:
        t.close()

    fixture = root / 'fixture.json'
    save_state(fixture, {'sessions': [{
        'key': {'provider': 'codex', 'source_id': 'fixture', 'native_id': first['id']},
        'title': 'Read-only conversation', 'cwd': str(folder), 'archived': False,
        'created_at': 1, 'updated_at': 1,
    }]})
    t = Terminal([binary, '--fixture', str(fixture), str(folder)], env)
    try:
        t.expect('Read-only conversation')
        check_archive_disabled('Fixture data is browse-only.')
        archive_requests(first, second, rejected, unverified)
        t.finish()
    finally:
        t.close()


def check_archive_recovery(root, binary):
    root.mkdir()
    home, folder = root / 'codex', root / 'project'
    home.mkdir()
    folder.mkdir()
    sessions = home / 'sessions'
    sessions.mkdir()
    tid = str(UUID(int=42))
    rollout = sessions / 'release.jsonl'
    rollout.write_text(json.dumps({'type': 'session_meta', 'payload': {'id': tid}}) + '\n'
                       + json.dumps({'type': 'turn_context', 'payload': {
                           'active_permission_profile': None}}) + '\n')
    selected = dict(id=tid, cwd=str(folder), name='Session with an active writer',
                    preview='Session with an active writer', createdAt=42, updatedAt=42,
                    archived=False, source='cli', status={'type': 'notLoaded'},
                    canAcceptDirectInput=True, path=str(rollout))
    other = {**selected, 'id': str(UUID(int=41)), 'name': 'Other session',
             'createdAt': 41, 'updatedAt': 41}
    store = home / 'threads.json'
    save_state(store, dict(chats={tid: selected, other['id']: other}, deleted=[]))
    env = {**os.environ, 'XDG_STATE_HOME': str(root / 'state'), 'TMPDIR': str(root),
           'GIT_CEILING_DIRECTORIES': str(root)}
    env.pop('TRACR_DEV_CONTROL', None)
    t = Terminal([binary, '--codex-home', str(home), '--codex-bin',
                  str(Path(__file__).resolve()), str(folder)], env)
    release_log = home / 'release.log'

    def update(**fields):
        save_state(store, {**json.loads(store.read_text()), **fields})

    def counts(requests, releases):
        saved = json.loads(store.read_text())
        assert saved.get('archive_requests', []) == [tid] * requests
        assert not saved['deleted'] and not saved['chats'][other['id']]['archived']
        calls = release_log.read_text().splitlines() if release_log.exists() else []
        assert calls == ['thread/resume', 'thread/unsubscribe'] * releases

    def confirm_release():
        t.expect('Release idle session…')
        t.send(b'\t\t\r')
        t.expect('Release this idle Codex session?')
        t.expect('>[ Back ]')

    try:
        t.inspect('ID: ' + tid)
        update(writer_on_read=tid)
        t.action('Archive session')
        t.expect('A Codex client still has this session open.')
        t.expect(f'{tid} already has an active writer')
        assert 'Release idle session…' not in t.text()
        t.send(b'\x1b')
        t.wait(lambda: 'A Codex client still has this session open.' not in t.text())
        counts(0, 0)
        update(writer_on_read=None, writer_on_archive=tid)
        t.action('Archive session')
        t.expect('A Codex client still has this session open.')
        t.send(b'j')
        t.send(b'\x1b')
        t.wait(lambda: 'A Codex client still has this session open.' not in t.text())
        counts(1, 0)
        assert not json.loads(store.read_text())['chats'][tid]['archived']
        t.inspect('ID: ' + tid)

        update(writer_on_archive=None)
        t.send(b'\r')
        t.expect('DISPOSABLE CODING TERMINAL')
        t.send(b'\x02')
        t.expect_focus('Sessions')
        t.action('Archive session')
        t.expect('Close listed terminals…')
        t.send(b'\x1b[Z\r')
        t.expect('Close 1 terminal?')
        assert not (home / 'terminal-closing').exists()
        t.send(b'\t\r')
        t.expect('The Tracr terminal closed.')
        counts(1, 0)

        update(shared={'loaded': {tid: {'type': 'idle'}}, 'attached': True})
        t.send(b'\t\r')
        confirm_release()
        counts(2, 0)
        update(shared={'loaded': {tid: {'type': 'active', 'activeFlags': []}}})
        t.send(b'\t\r')
        t.expect('no longer confirmed idle')
        counts(2, 0)

        update(shared={'loaded': {tid: {'type': 'idle'}}, 'attached': True})
        t.send(b'\t\r')
        confirm_release()
        t.send(b'\t\r')
        t.expect('Close the attached Codex client')
        counts(3, 1)

        update(shared={'loaded': {tid: {'type': 'idle'}}})
        t.send(b'\t\r')
        confirm_release()
        t.send(b'\t\r')
        t.expect('The idle session was released.')
        counts(4, 2)
        t.send(b'\t\r')
        t.expect('Codex session archived.')
        counts(5, 2)
        assert json.loads(store.read_text())['chats'][tid]['archived']
        t.finish()
    finally:
        t.close()


def check_native(root, binary, codex):
    sys.path.insert(0, str(Path(__file__).resolve().parents[3] / 'scripts'))
    import probe_codex_relocation as probe

    probe.ALLOWED_METHODS |= {'thread/fork'}

    fixture_root = root / 'session-archive'
    fixture = probe.prepare_fixture(codex, fixture_root, 'legacy')
    session_env = fixture['env']
    tid = fixture['baseline']['id']
    folder = Path(fixture['baseline']['cwd'])
    t = Terminal([binary, '--codex-home', session_env['CODEX_HOME'], '--codex-bin', codex,
                  str(folder)], session_env)
    try:
        t.inspect('ID: ' + tid)
        t.action('Archive session')
        t.expect('Codex session archived.')
        t.action('Show archived sessions')
        t.inspect('ID: ' + tid)
        server = probe.Server(codex, fixture_root, session_env)
        try:
            assert any(thread['id'] == tid for thread in server.call('thread/list', {
                'useStateDbOnly': True, 'archived': True,
            })['data'])
        finally:
            server.close()
        t.send(b'\x1b[B\x1b[3;2~')
        t.expect('Permanently delete this Codex session?')
        t.expect('Status Archived')
        t.send(b'\t')
        t.expect('>[ Delete session ]')
        t.send(b'\r')
        t.expect('Codex session deleted.')
        assert folder.is_dir()
        t.finish()
    finally:
        t.close()

    fixture_root = root / 'session-delete'
    fixture = probe.prepare_fixture(codex, fixture_root, 'legacy')
    session_env = fixture['env']
    tid = fixture['baseline']['id']
    folder = Path(fixture['baseline']['cwd'])
    t = Terminal([binary, '--codex-home', session_env['CODEX_HOME'], '--codex-bin', codex,
                  str(folder)], session_env)
    try:
        t.inspect('ID: ' + tid)
        t.send(b'\x1b[B\x1b[3;2~')
        t.expect('Permanently delete this Codex session?')
        t.send(b'\t')
        t.expect('>[ Delete session ]')
        t.send(b'\r')
        t.expect('Codex session deleted.')
        assert folder.is_dir()
        t.finish()
    finally:
        t.close()

    env = probe.environment(root)
    env.update(GIT_CONFIG_GLOBAL='/dev/null', GIT_CONFIG_NOSYSTEM='1')
    main, worktree, git = setup(root, env)
    server = probe.Server(codex, root, env)
    try:
        ids = []
        for folder in (worktree, worktree, main):
            thread = server.call('thread/start', {
                'cwd': str(folder), 'modelProvider': 'probe', 'model': 'probe',
                'historyMode': 'paginated' if not ids else 'legacy',
                'approvalPolicy': 'never', 'sandbox': 'read-only',
            })['thread']
            ids.append(thread['id'])
            server.call('thread/inject_items', {'threadId': thread['id'], 'items': [
                {'type': 'message', 'role': 'user', 'content': [
                    {'type': 'input_text', 'text': 'Disposable test conversation'},
                ]},
            ]})
    finally:
        server.close()
    server = probe.Server(codex, root, env)
    try:
        server.call('thread/archive', {'threadId': ids[1]})
        side = server.call('thread/fork', {
            'threadId': ids[0], 'attachToSource': True, 'excludeTurns': True,
        })['thread']
        assert side['attachedToThreadId'] == ids[0]
    finally:
        server.close()

    t = Terminal([binary, '--codex-home', env['CODEX_HOME'], '--codex-bin', codex, str(worktree)],
                 env, start_tab='Sessions')
    try:
        expect_selected_worktree(t, 'feature *')
        t.expect_action('Discard worktree')
        open_discard(t)
        t.expect('3 Codex conversations remaining')
        confirm(t)
        t.expect('Worktree, local branch, and conversations discarded')
        t.finish()
    finally:
        t.close()
    verify_git(main, worktree, git)
    server = probe.Server(codex, root, env)
    try:
        for tid in [*ids[:2], side['id']]:
            try:
                server.call('thread/read', {'threadId': tid, 'includeTurns': False})
            except probe.RPCError as error:
                assert f'thread not loaded: {tid}' in str(error)
            else:
                raise AssertionError(f'Deleted thread still readable: {tid}')
        assert server.call('thread/read', {'threadId': ids[2]})['thread']['id'] == ids[2]
    finally:
        server.close()


if __name__ == '__main__':
    if sys.argv[1] == 'app-server':
        fake()
    elif sys.argv[1] in ('resume', '--cd') or sys.argv[1:3] == ['--remote', 'unix://']:
        fake_terminal()
    else:
        scratch = Path('.tmp').resolve()
        scratch.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='tracr-discard-', dir=scratch) as directory:
            root = Path(directory)
            binary = str(Path(sys.argv[1]).resolve())
            if len(sys.argv) == 3:
                check_native(root, binary, str(Path(sys.argv[2]).resolve()))
            else:
                check_local_terminals(root / 'local-terminals', binary)
                check_selected_sessions(root / 'selected-sessions', binary)
                check_archive(root / 'archive-sessions', binary)
                check_archive_recovery(root / 'archive-recovery', binary)
                check_fake(root, binary)
                for scenario in ('resume', 'changed', 'release', 'tip'):
                    check_writer_recovery(root / ('writer-' + scenario), binary, scenario)
        print('worktree discard: passed')
