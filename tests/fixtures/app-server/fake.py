#!/usr/bin/env python3
"""Scripted metadata-only app server. Configuration comes from its disposable home."""
import json
import os
import sys
import time
from pathlib import Path
home = Path(os.environ['CODEX_HOME'])
settings = json.loads((home / 'fake.json').read_text())
# A tiny WebSocket peer for the byte-proxy path; standard-library only.
if sys.argv[1:] == ['app-server', 'proxy']:
    import base64
    import hashlib
    import struct
    if not settings.get('live_threads') and not settings.get('live_enabled'):
        sys.exit(0)
    stream = sys.stdin.buffer
    headers = {}
    stream.readline()
    while True:
        line = stream.readline().strip()
        if not line: break
        name, value = line.split(b':', 1)
        headers[name.lower()] = value.strip()
    accept = base64.b64encode(hashlib.sha1(headers[b'sec-websocket-key'] + b'258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest())
    sys.stdout.buffer.write(b'HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ' + accept + b'\r\n\r\n')
    sys.stdout.buffer.flush()
    with (home/'live_requests.jsonl').open('a', buffering=1) as log:
        while True:
            header = stream.read(2)
            if not header: break
            opcode = header[0] & 15
            length = header[1] & 127
            if length == 126: length = struct.unpack('!H', stream.read(2))[0]
            if length == 127: length = struct.unpack('!Q', stream.read(8))[0]
            mask = stream.read(4) if header[1] & 128 else None
            payload = stream.read(length)
            if mask: payload = bytes(v ^ mask[i%4] for i,v in enumerate(payload))
            if opcode == 8: break
            if opcode != 1: continue
            request = json.loads(payload)
            log.write(json.dumps(request)+'\n')
            settings = json.loads((home/'fake.json').read_text())
            if settings.get('live_disconnect'): break
            if settings.get('live_delay'): time.sleep(settings['live_delay'])
            method = request['method']
            assert method in ('initialize', 'initialized', 'thread/loaded/list', 'thread/read'), method
            if method == 'initialized': continue
            threads = settings.get('live_threads', {})
            params = request['params']
            if method == 'initialize': result = {'userAgent':'live-fake'}
            elif method == 'thread/loaded/list':
                start = int(params.get('cursor') or 0)
                ids = list(threads)
                next_cursor = str(start+2) if start+2 < len(ids) else None
                if settings.get('live_repeat_cursor'): next_cursor = '2'
                result = {'data':ids[start:start+2], 'nextCursor':next_cursor}
            else:
                assert params['includeTurns'] is False
                tid = params['threadId']
                result = {'thread':{'id':tid, 'status':threads[tid], 'source':settings.get('live_source', 'cli'), **settings.get('live_metadata', {}).get(tid, {})}}
            response = json.dumps({'id':request['id'], 'result':result}).encode()
            prefix = bytes([129, len(response)]) if len(response) < 126 else bytes([129,126])+struct.pack('!H',len(response))
            sys.stdout.buffer.write(prefix+response)
            sys.stdout.buffer.flush()
    sys.exit(0)
launch_args = sys.argv[1:]
if '--remote' in launch_args:
    option = launch_args.index('--remote')
    launch_args = launch_args[:option] + launch_args[option + 2:]
if launch_args and launch_args[0] in ('resume', '--cd'):
    import signal
    import termios
    import tty
    if settings.get('ignore_term'):
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
    tty.setraw(0)
    marker = launch_args[-1] if settings.get('attention_terminal_marker') and launch_args[0] == 'resume' else None
    def report_size(*_):
        if marker and _:
            height = os.get_terminal_size(0).lines
            os.write(1, f'\x1b7\x1b[{height-1};1HCOMPOSER {marker}\x1b8'.encode())
        if settings.get('report_size'):
            # Rapid drawer/fullscreen changes can deliver nested SIGWINCH signals.
            previous = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGWINCH})
            try:
                size = os.get_terminal_size(0)
                record = home / f'terminal-size-{os.getpid()}.tmp'
                record.write_text(json.dumps(dict(columns=size.columns, rows=size.lines, pid=os.getpid())))
                record.replace(home / f'terminal-size-{os.getpid()}.json')
                record.write_text((home / f'terminal-size-{os.getpid()}.json').read_text())
                record.replace(home / 'terminal-size.json')
            finally:
                signal.pthread_sigmask(signal.SIG_SETMASK, previous)
    signal.signal(signal.SIGWINCH, report_size)
    report_size()
    launch_record = home / f'launch-{os.getpid()}.tmp'
    launch_record.write_text(json.dumps(dict(
        args=sys.argv[1:], cwd=os.getcwd(), home=os.environ['CODEX_HOME'],
        foreground=os.tcgetpgrp(0) == os.getpgrp(), pid=os.getpid(),
        launch_token=os.environ.get('TRACR_FIXTURE_LAUNCH_TOKEN'))))
    launch_record.replace(home / f'launch-{os.getpid()}.json')
    launch_record.write_text((home / f'launch-{os.getpid()}.json').read_text())
    launch_record.replace(home / 'launch.json')
    if settings.get('report_new_session_id') and launch_args[0] == '--cd':
        thread_id = f'{os.getpid():08x}-0000-4000-8000-abcdef000000'
        os.write(1, f'\x1b]0;{thread_id}\x07'.encode())
    os.write(1, b'FAKE CODING SESSION\r\n')
    if settings.get('scroll_fixture'):
        height = os.get_terminal_size(0).lines
        composer = f'COMPOSER {marker}' if marker else 'COMPOSER'
        os.write(1, f'\x1b[{height-1};1H{composer}\x1b[1;{height-2}r\x1b[{height-2};1H'.encode())
        for index in range(200):
            os.write(1, f'\r\n\x1b[31mHISTORY-{index:04}\x1b[0m'.encode())
        os.write(1, f'\x1b[r\x1b[{height-1};9H'.encode())
    if settings.get('review_mouse'):
        os.write(1, b'\x1b[?1000h\x1b[?1006h')
    updates = 0
    report_key_events = False
    while True:
        key = os.read(0, 1)
        if key == b'\r' and settings.get('attention_hosted_fixture'):
            if json.loads((home / 'fake.json').read_text()).get('attention_hosted_turn') == Path.cwd().name:
                os.write(1, b'\x1b]7501;state=working:app=codex\x07\x1b]7501;state=idle:app=codex\x07')
        if settings.get('session_title_fixture'):
            if key in (b'1', b'2', b'3'):
                thread_id = f'{int(key):08d}-0000-4000-8000-abcdef000000'
                if key != b'1':
                    thread_id = thread_id[:29] + '...'
                os.write(1, f'\x1b]0;{thread_id}\x07'.encode())
            if key == b'?':
                os.write(1, b'\x1b]0;invalid-title\x1b\\')
        if settings.get('scroll_fixture'):
            with (home/'terminal-input.bin').open('ab') as inputs:
                inputs.write(key)
        if settings.get('shared_update') and key == b'b':
            updates += 1
            height = os.get_terminal_size(0).lines
            if updates == 2:
                os.write(1, f'\x1b[{height};1H\r\n'.encode())
            os.write(1, f'\x1b[{height-1};9H\x1b[K SHARED-UPDATE-{updates}'.encode())
        if settings.get('shared_update') and key == b'e':
            report_key_events = True
            os.write(1, b'\x1b[>10u KEY-EVENTS')
        if report_key_events and key == b'u':
            report_key_events = False
            os.write(1, b'\x1b[<u KEY-EVENTS-DONE')
        if key == b'\x03':
            os.kill(os.getpid(), signal.SIGINT)
        if key == b'x':
            if launch_args[0] == '--cd':
                (home / 'created.json').write_text(json.dumps({'cwd': os.getcwd()}))
            sys.exit(settings.get('resume_exit', 0))
with (home / 'requests.jsonl').open('a', buffering=1) as log:
    for line in sys.stdin:
        request = json.loads(line)
        log.write(json.dumps(request) + '\n')
        method = request['method']
        settings = json.loads((home / 'fake.json').read_text())
        if 'id' not in request:
            continue
        if method == 'initialize':
            if settings.get('startup_gates'):
                while not (home / 'release-initialize').exists():
                    time.sleep(.01)
            result = {'userAgent': 'fake'}
        elif method == 'thread/list':
            if settings.get('exit'):
                sys.exit(7)
            if settings.get('timeout'):
                time.sleep(30)
            params = request['params']
            if params.get('useStateDbOnly') and settings.get('db_unavailable'):
                print(json.dumps({'id':request['id'],'error':{'code':-32603,'message':'state DB unavailable'}}),flush=True)
                continue
            assert 'exec' in params['sourceKinds'] and 'subAgent' in params['sourceKinds']
            assert params['modelProviders'] == []
            assert 'cwd' not in params and 'projectId' not in params and 'sectionId' not in params
            archived = params['archived']
            cursor = params.get('cursor')
            if settings.get('startup_gates') and not params['useStateDbOnly'] and not archived and not cursor:
                while not (home / 'release-reconciliation').exists():
                    time.sleep(.01)
            suffix = 'archive' if archived else ('second' if cursor else 'first')
            item = dict(id=suffix, name='Task '+suffix, preview='', cwd=str(home / 'listed'),
                        createdAt=100, updatedAt=200, source='exec', gitInfo={'branch':'main'})
            result = {'data':[item], 'nextCursor':None if archived or cursor else 'page-2'}
            if not archived and not cursor:
                result['data'].extend(dict(item, **row) for row in settings.get('extra_threads', []))
                result['data'].extend(
                    dict(item, id=f'benchmark-{i}', cwd=folder, updatedAt=100)
                    for i, folder in enumerate(settings.get('benchmark_folders', []))
                )
            if settings.get('session_title_fixture') and params['useStateDbOnly'] and not archived and not cursor:
                result['data'].extend(
                    dict(item, id=thread_id, name=metadata.get('name'),
                         preview=metadata.get('preview', ''))
                    for thread_id, metadata in settings.get('session_titles', {}).items()
                )
            if settings.get('startup_gates') and not params['useStateDbOnly'] and not archived and not cursor:
                result['data'].append(dict(item, id='reconciled-only'))
            if (home / 'created.json').exists() and not archived and not cursor:
                result['data'].insert(0, dict(item, id='created', name='New session', cwd=json.loads((home / 'created.json').read_text())['cwd'], updatedAt=300))
            if settings.get('guardians'):
                guardian = dict(item, id='guardian-'+suffix, name='Internal review', source={'subAgent':{'other':'guardian'}})
                if not archived and not cursor:
                    result['data'] = [guardian]  # A hidden-only page must not end pagination.
                else:
                    result['data'].extend([guardian, dict(guardian, id='legacy-'+suffix, source={'subagent':{'other':'guardian'}})])
                    result['data'].append(dict(item, id='other-'+suffix, source={'subAgent':{'other':'worker'}}))
                    item['name'] = 'Guardian review'  # Ordinary sessions with this name must remain visible.
            if settings.get('malformed'):
                result['data'].append({'id':'invalid'})
            for row in result['data']:
                if folder := settings.get('db_folders', {}).get(row.get('id')):
                    row['cwd'] = folder
            if params.get('useStateDbOnly') and settings.get('db_empty'):
                result={'data':[],'nextCursor':None}
            if params.get('useStateDbOnly') and settings.get('db_cwd'):
                for row in result['data']: row['cwd']=settings['db_cwd']
            print(json.dumps({'method':'thread/status/changed','params':{}}), flush=True)
        elif method == 'thread/turns/list' and request['params'].get('itemsView') == 'notLoaded':
            params = request['params']
            thread = params['threadId']
            assert params == dict(threadId=thread, itemsView='notLoaded', limit=1, sortDirection='desc')
            if thread == 'second' and (gate := settings.get('attention_gate')):
                (home / f'attention-{gate}.waiting').write_text(str(os.getpid()))
                while not (home / f'attention-{gate}.release').exists():
                    time.sleep(.01)
            result = {'data': settings.get('attention_turns', {}).get(thread, [])[:1], 'nextCursor': None}
        elif method == 'thread/turns/list' and 'visible_turns' in settings:
            params = request['params']
            assert params['threadId'] == 'transcript-session'
            assert params['itemsView'] == 'full'
            assert params['sortDirection'] == 'asc'
            if settings.get('legacy_history'):
                print(json.dumps({'id': request['id'], 'error': {
                    'code': -32601, 'message': 'Method not found'}}), flush=True)
                continue
            turn_pages = settings['visible_turns']
            if params['cursor'] is None:
                result = {'data': turn_pages[:1], 'nextCursor': 'next-history-page'}
            else:
                assert params['cursor'] == 'next-history-page'
                result = {'data': turn_pages[1:], 'nextCursor': None}
        elif method == 'thread/read' and settings.get('legacy_history'):
            assert request['params'] == dict(threadId='transcript-session', includeTurns=True)
            result = {'thread': {'id': 'transcript-session', 'turns': settings['visible_turns']}}
        elif method == 'thread/turns/list' and 'review_turns' in settings:
            assert request['params'] == dict(threadId='first', itemsView='full', limit=5, sortDirection='desc')
            if gate := settings.get('review_gate'):
                waiting = home / f'review-{gate}.waiting'
                pending = waiting.with_suffix('.pending')
                pending.write_text(str(os.getpid()))
                pending.replace(waiting)
                while not (home / f'review-{gate}.release').exists():
                    time.sleep(.01)
            result = {'data': settings['review_turns'], 'nextCursor': None}
        elif method == 'thread/turns/list' and 'attention_turns' in settings:
            thread = request['params']['threadId']
            assert request['params'] == dict(threadId=thread, itemsView='full', limit=5, sortDirection='desc')
            result = {'data': settings['attention_turns'].get(thread, []), 'nextCursor': None}
        elif method == 'thread/read':
            assert request['params']['includeTurns'] is False
            thread_id = request['params']['threadId']
            if (settings.get('session_title_fixture') or settings.get('report_new_session_id')) and '-0000-4000-8000-' in thread_id:
                metadata = settings.get('session_titles', {}).get(thread_id)
                if metadata is None:
                    print(json.dumps({'id': request['id'], 'error': {
                        'code': -32600, 'message': f'thread not loaded: {thread_id}'}}), flush=True)
                    continue
                if metadata.get('delay'):
                    time.sleep(metadata['delay'])
                result = {'thread': {'id': thread_id, **metadata}}
                print(json.dumps({'id': request['id'], 'result': result}), flush=True)
                continue
            if settings.get('read_wait'):
                while not (home / 'release').exists():
                    time.sleep(.02)
            result = {'thread':dict(id=request['params']['threadId'], name='Task', cwd=settings.get('read_cwd', str(home/'resume')), canAcceptDirectInput=settings.get('direct', True), createdAt=100, updatedAt=200, source='exec')}
            if 'read_path' in settings:
                result['thread']['path'] = settings['read_path']
            if settings.get('guardian_read'):
                result['thread']['source'] = {'subAgent':{'other':'guardian'}}
        else:
            raise AssertionError('Forbidden RPC method: '+method)
        print(json.dumps({'id':request['id'], 'result':result}), flush=True)
