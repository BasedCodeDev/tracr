#!/usr/bin/env python3
"""Disposable shared-server peer for explicit release; stdio delegates to relink fake."""
import json, os, sys, time, runpy
from pathlib import Path
if sys.argv[1:]==['--version']:
    print('codex-cli 0.169.0');raise SystemExit
home=Path(os.environ['CODEX_HOME'])
settings=json.loads((home/'native.json').read_text())

def save_settings(state):
    staging = home / f'.native-{os.getpid()}.tmp'
    staging.write_text(json.dumps(state))
    staging.replace(home / 'native.json')

if sys.argv[1:2] == ['resume']:
    import signal

    assert sys.argv[-1] == 'session' and settings.get('managed'), sys.argv

    def detach(_signal, _frame):
        native = home / 'native.json'
        state = json.loads(native.read_text())
        state['attached'] = False
        if not state.get('keep_side_loaded'):
            state['side_loaded'] = False
        save_settings(state)
        (home / 'terminal-closed').touch()
        raise SystemExit

    signal.signal(signal.SIGTERM, detach)
    (home / 'terminal-started').touch()
    print('DISPOSABLE IDLE CODEX TERMINAL', flush=True)
    while True:
        signal.pause()
if sys.argv[1:]==['app-server','proxy']:
    import base64
    import hashlib
    import struct
    if settings.get('unavailable'):
        sys.exit(0)
    (home/'proxy.pid').write_text(str(os.getpid()))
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
            settings = json.loads((home/'native.json').read_text())
            if settings.get('live_disconnect'): break
            method = request['method']
            if method == 'initialized': continue
            params = request.get('params', {})
            if method == 'initialize': result = {'codexHome': settings.get('server_home', str(home))}
            elif method == 'thread/loaded/list':
                ids = ['session'] if settings.get('loaded') else []
                if settings.get('side_loaded'):
                    ids.append('side-fixture')
                result = {'data':ids, 'nextCursor':None}
            elif method == 'thread/read':
                result = {'thread':dict(id='session', createdAt=100, cwd=settings['cwd'], path=str(home/'sessions/fixture.jsonl'), status=settings.get('status',{'type':'idle'}))}
                if 'attached_to' in settings:
                    result['thread'].update(
                        attachedToThreadId=settings['attached_to'],
                        name=settings['title'],
                        updatedAt=settings.get('updated_at', 200),
                    )
                if params.get('threadId') == 'side-fixture':
                    result = {'thread':dict(
                        id='side-fixture', createdAt=101, updatedAt=201, cwd=settings['cwd'],
                        path=str(home/'sessions/side-fixture.jsonl'), name='Managed side chat',
                        attachedToThreadId='session', status=settings.get('side_status', {'type':'idle'}),
                    )}
            elif method == 'thread/turns/list':
                turn = settings.get('active_turn')
                if 'replace_turn' in settings:
                    settings['active_turn'] = settings.pop('replace_turn')
                    save_settings(settings)
                result = {'data': [{'id': turn, 'status': 'inProgress'}] if turn else []}
            elif method == 'turn/interrupt':
                assert params == {'threadId': 'session', 'turnId': settings['active_turn']}, params
                time.sleep(settings.get('interrupt_delay', 0))
                settings.pop('active_turn')
                settings['status'] = {'type': 'idle'}
                save_settings(settings)
                result = {}
            elif method == 'thread/backgroundTerminals/list':
                field = 'side_terminals' if params['threadId'] == 'side-fixture' else 'terminals'
                entries=settings.get(field, [])
                if entries is True: entries=[dict(processId='p1',itemId='i1',command='sleep 300',cwd=settings['cwd'])]
                if entries is False: entries=[]
                start=int(params.get('cursor') or 0);size=settings.get('terminal_page_size',100)
                result={'data':entries[start:start+size], 'nextCursor':str(start+size) if start+size<len(entries) else None}
                if 'replace_terminals' in settings:
                    settings[field] = settings.pop('replace_terminals')
                    save_settings(settings)
                if settings.get('malformed_terminals'): result={'data':None}
                if settings.get('repeated_cursor'): result={'data':[], 'nextCursor':'1'}
            elif method == 'thread/backgroundTerminals/terminate':
                field = 'side_terminals' if params['threadId'] == 'side-fixture' else 'terminals'
                entries=settings.get(field, [])
                if entries is True: entries=[dict(processId='p1',itemId='i1',command='sleep 300',cwd=settings['cwd'])]
                time.sleep(settings.get('terminate_delay', 0))
                mode=settings.get('terminate_mode','success')
                if mode != 'remains': entries=[e for e in entries if e['processId']!=params['processId']]
                if settings.get('new_terminal'): entries.append(settings.pop('new_terminal'))
                if settings.get('active_after_stop'): settings['status']={'type':'active','activeFlags':[]}
                settings[field]=entries
                save_settings(settings)
                result={} if mode=='malformed' else {'terminated':mode!='false_removed'}
            elif method == 'thread/resume':
                assert params == {'threadId':'session','excludeTurns':True,'config':{'thread_unload_delay_secs':0}},params
                if settings.get('stall'): time.sleep(60)
                time.sleep(settings.get('release_delay',0))
                result = {'thread':{'id':'session','createdAt':100},'cwd':settings['cwd'],'runtimeWorkspaceRoots':[settings['cwd']], 'sandbox':{'type':'readOnly','networkAccess':False},'model':'probe','modelProvider':'probe','approvalPolicy':'never','activePermissionProfile':None}
            elif method == 'thread/unsubscribe':
                if not settings.get('attached'):
                    settings['loaded']=False
                    save_settings(settings)
                result = {}
            else: raise AssertionError(method)
            response = json.dumps({'id':request['id'], 'result':result}).encode()
            prefix = bytes([129, len(response)]) if len(response) < 126 else bytes([129,126])+struct.pack('!H',len(response))
            sys.stdout.buffer.write(prefix+response)
            sys.stdout.buffer.flush()
    sys.exit(0)
runpy.run_path(str(Path(__file__).with_name('relink_fake.py')), run_name='__main__')
