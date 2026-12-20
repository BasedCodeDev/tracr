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

if sys.argv[1:] == ['app-server', 'daemon', 'restart', '--help']:
    if settings.get('restart_supported'):
        print("Usage: codex app-server daemon restart [OPTIONS]")
    raise SystemExit

if sys.argv[1:] == ['app-server', 'daemon', 'restart']:
    assert settings['restart_supported']
    settings['loaded'] = False
    for member in settings['members'].values():
        member['loaded'] = False
    save_settings(settings)
    with (home / 'restart').open('a') as requests:
        requests.write('restart\n')
    raise SystemExit

if sys.argv[1:2] == ['resume']:
    import signal

    tid = sys.argv[-1]
    root_id = settings.get('session_id', 'session')
    assert (settings.get('managed') or settings.get('hosted_client')) and (tid == root_id or tid in settings['members']), sys.argv
    suffix = '' if tid == root_id else '-' + tid

    def detach(_signal, _frame):
        native = home / 'native.json'
        state = json.loads(native.read_text())
        owner = state if tid == root_id else state['members'][tid]
        owner['attached'] = False
        for member in state.get('members', {}).values():
            if member.get('shared_terminal') == tid:
                member['attached'] = False
                member['loaded'] = False
        if tid == root_id and not state.get('keep_side_loaded'):
            state['side_loaded'] = False
        save_settings(state)
        (home / ('terminal-closed' + suffix)).touch()
        raise SystemExit

    if settings.get('writer_rollouts'):
        import fcntl
        locks = home / 'thread-writer-locks'
        locks.mkdir(exist_ok=True)
        open_files = []
        for writer_id, path in settings['writer_rollouts'].items():
            writer = (locks / (writer_id + '.lock')).open('a')
            fcntl.flock(writer, fcntl.LOCK_EX | fcntl.LOCK_NB)
            open_files.extend((writer, Path(path).open('r')))
        (home / 'writer.pid').write_text(str(os.getpid()))

    signal.signal(signal.SIGTERM, detach)
    (home / ('terminal-started' + suffix)).write_text(str(os.getpid()))
    print('DISPOSABLE IDLE CODEX TERMINAL', flush=True)
    switches = settings.get('terminal_switches')
    if switches:
        import tty
        tty.setcbreak(sys.stdin.fileno())
        while key := os.read(sys.stdin.fileno(), 1):
            selected = switches[key.decode()]
            print(f'\x1b]0;{selected}\x07Viewing {selected}', flush=True)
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
            tid = params.get('threadId', 'session')
            member = settings.get('members', {}).get(tid)
            target = settings if member is None else member
            if method.startswith(('thread/', 'turn/')) and 'threadId' in params:
                allowed = {settings.get('session_id', 'session'), 'side-fixture', *settings.get('members', {})}
                if settings.get('managed_spawn') and method == 'thread/read':
                    allowed.add('parent')
                assert tid in allowed, params
            if method == 'initialize':
                if (params['clientInfo']['name'] == 'tracr_release'
                        and settings.pop('unload_before_stop', False)):
                    settings['loaded'] = False
                    save_settings(settings)
                result = {'codexHome': settings.get('server_home', str(home))}
            elif method == 'thread/loaded/list':
                ids = [settings.get('session_id', 'session')] if settings.get('loaded') else []
                if settings.get('side_loaded'):
                    ids.append('side-fixture')
                ids.extend(k for k, v in settings.get('members', {}).items() if v.get('loaded'))
                result = {'data':ids, 'nextCursor':None}
            elif method == 'thread/read':
                result = {'thread':dict(id=settings.get('session_id','session'), createdAt=100, cwd=settings['cwd'], path=str(home/'sessions/fixture.jsonl'), status=settings.get('status',{'type':'idle'}))}
                result['thread'].update(name=settings.get('title', 'Relink fixture'),
                                        updatedAt=settings.get('updated_at', 200))
                if settings.get('managed_spawn'):
                    result['thread'].update(parentThreadId='parent', canAcceptDirectInput=False)
                    if params['threadId'] == 'parent':
                        result = {'thread': {'id': 'parent', 'name': 'Activity Menu Shortcut'}}
                if 'attached_to' in settings:
                    result['thread']['attachedToThreadId'] = settings['attached_to']
                if params.get('threadId') == 'side-fixture':
                    result = {'thread':dict(
                        id='side-fixture', createdAt=101, updatedAt=201, cwd=settings['cwd'],
                        path=str(home/'sessions/side-fixture.jsonl'), name='Managed side chat',
                        attachedToThreadId='session', status=settings.get('side_status', {'type':'idle'}),
                    )}
                elif member is not None:
                    thread = dict(id=tid, createdAt=member['created_at'],
                                  updatedAt=member.get('live_updated_at', member['created_at']),
                                  cwd=settings['cwd'], path=str(home/'sessions'/(tid+'.jsonl')),
                                  name=member['title'], status=member.get('status', {'type':'idle'}))
                    thread.update({k: member[k] for k in ('parentThreadId', 'attachedToThreadId', 'source') if k in member})
                    result = {'thread':thread}
            elif method == 'thread/turns/list':
                turn = target.get('active_turn')
                if 'replace_turn' in settings:
                    settings['active_turn'] = settings.pop('replace_turn')
                    save_settings(settings)
                result = {'data': [{'id': turn, 'status': 'inProgress'}] if turn else []}
            elif method == 'turn/interrupt':
                assert params == {'threadId': tid, 'turnId': target['active_turn']}, params
                time.sleep(settings.get('interrupt_delay', 0))
                target.pop('active_turn')
                target['status'] = {'type': 'idle'}
                save_settings(settings)
                result = {}
            elif method == 'thread/backgroundTerminals/list':
                field = 'side_terminals' if params['threadId'] == 'side-fixture' else 'terminals'
                entries=target.get(field, [])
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
                entries=target.get(field, [])
                if entries is True: entries=[dict(processId='p1',itemId='i1',command='sleep 300',cwd=settings['cwd'])]
                time.sleep(settings.get('terminate_delay', 0))
                mode=settings.get('terminate_mode','success')
                if mode != 'remains': entries=[e for e in entries if e['processId']!=params['processId']]
                if settings.get('new_terminal'): entries.append(settings.pop('new_terminal'))
                if settings.get('active_after_stop'): settings['status']={'type':'active','activeFlags':[]}
                target[field]=entries
                save_settings(settings)
                result={} if mode=='malformed' else {'terminated':mode!='false_removed'}
            elif method == 'thread/settings/update':
                assert params['threadId'] == settings.get('session_id', 'session') and settings['loaded']
                settings['cwd'] = params['cwd']
                save_settings(settings)
                result = {}
            elif method == 'thread/resume' and 'config' not in params:
                assert params == {'threadId': settings.get('session_id', 'session'), 'excludeTurns': True} and settings['loaded']
                cwd = settings['cwd']
                thread = dict(id=tid, createdAt=100, cwd=cwd, path=str(home/'sessions/fixture.jsonl'),
                              source='cli', historyMode='legacy', canAcceptDirectInput=True,
                              environments=[dict(environmentId='local', cwd=cwd, runtimeWorkspaceRoots=[cwd])])
                result = dict(thread=thread, cwd=cwd, runtimeWorkspaceRoots=[cwd], model='probe',
                              modelProvider='probe', approvalPolicy='never', activePermissionProfile=None,
                              sandbox=dict(type='readOnly', networkAccess=False))
            elif method == 'thread/resume':
                assert params == {'threadId':tid,'excludeTurns':True,'config':{'thread_unload_delay_secs':0}},params
                if settings.get('stall'): time.sleep(60)
                time.sleep(settings.get('release_delay',0))
                result = {'thread':{'id':tid,'createdAt':target.get('created_at',100)},'cwd':settings['cwd'],'runtimeWorkspaceRoots':[settings['cwd']], 'sandbox':{'type':'readOnly','networkAccess':False},'model':'probe','modelProvider':'probe','approvalPolicy':'never','activePermissionProfile':None}
            elif method == 'thread/unsubscribe':
                if not target.get('attached'):
                    target['loaded']=False
                if 'profile_after_unsubscribe' in settings:
                    settings['recorded_profile'] = settings.pop('profile_after_unsubscribe')
                save_settings(settings)
                result = {}
            else: raise AssertionError(method)
            response = json.dumps({'id':request['id'], 'result':result}).encode()
            prefix = bytes([129, len(response)]) if len(response) < 126 else bytes([129,126])+struct.pack('!H',len(response))
            sys.stdout.buffer.write(prefix+response)
            sys.stdout.buffer.flush()
    sys.exit(0)
runpy.run_path(str(Path(__file__).with_name('relink_fake.py')), run_name='__main__')
