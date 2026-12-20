#!/usr/bin/env python3
"""Stateful protocol double exclusively for disposable relinking terminal tests."""
import fcntl
import json
import os
from pathlib import Path
import sys

if sys.argv[1:]==['--version']:
    print('codex-cli 0.169.0');raise SystemExit
home=Path(os.environ['CODEX_HOME'])
if sys.argv[1:]==['app-server','proxy']:raise SystemExit(1)
assert sys.argv[1:]==['app-server','--stdio'],sys.argv
def write_metadata(path, text):
    staged = path.with_name(f'.{path.name}.{os.getpid()}')
    staged.write_text(text)
    staged.replace(path)

lock=None
for line in sys.stdin:
    request=json.loads(line)
    if 'id' not in request:continue
    with (home/'requests.jsonl').open('a') as log:log.write(line)
    state=json.loads((home/'native.json').read_text())
    session_id=state.get('session_id', 'session')
    metadata=home/'sessions'/'fixture.jsonl'
    metadata.parent.mkdir(exist_ok=True)
    recorded=state.get('recorded_profile', state.get('profile'))
    if isinstance(recorded,str):recorded={'id':recorded}
    write_metadata(metadata, json.dumps({'type':'session_meta','payload':{'id':session_id}})+'\n'+json.dumps({'type':'turn_context','payload':{'active_permission_profile':recorded}})+'\n')
    thread=dict(path=str(metadata),id=session_id,name=state.get('title', 'Relink fixture'),preview='',cwd=state['cwd'],createdAt=100,updatedAt=state.get('updated_at', 200),source='cli',historyMode='legacy',model='probe',modelProvider='probe',canAcceptDirectInput=True)
    if 'attached_to' in state:thread['attachedToThreadId']=state['attached_to']
    if state.get('spawned'):
        thread['parentThreadId'] = 'parent'
        thread['source'] = {'subAgent': {'threadSpawn': {'parentThreadId': 'parent', 'agentPath': '/root/picker'}}}
    side = metadata.with_name('side-fixture.jsonl')
    side_thread = dict(id='side-fixture', name='Managed side chat', createdAt=101, updatedAt=201,
                       cwd=state['cwd'], path=str(side), attachedToThreadId=session_id)
    if state.get('managed'):
        write_metadata(side, json.dumps({'type':'session_meta','payload':{'id':'side-fixture'}})+'\n')
    members = {}
    for tid, member in state.get('members', {}).items():
        path = metadata.with_name(tid + '.jsonl')
        write_metadata(path, json.dumps({'type':'session_meta','payload':{'id':tid}})+'\n'
                       + json.dumps({'type':'turn_context','payload':{'active_permission_profile':recorded}})+'\n')
        record = dict(thread, id=tid, path=str(path), name=member['title'],
                      createdAt=member['created_at'], updatedAt=member.get('saved_updated_at', member['created_at']))
        record.update({k: member[k] for k in ('parentThreadId', 'attachedToThreadId') if k in member})
        members[tid] = record
    method=request['method'];params=request.get('params',{})
    try:
        if method=='initialize':result={}
        elif method=='thread/list':
            included = params.get('archived', False) == state.get('archived', False)
            included &= params.get('attachedToThreadId') == state.get('attached_to')
            if 'attachedToThreadId' in params:
                included &= thread.get('attachedToThreadId') == params['attachedToThreadId']
            elif 'parentThreadId' in params:
                included &= thread.get('parentThreadId') == params['parentThreadId']
            else:
                included &= 'attached_to' not in state
                if state.get('spawned'):
                    included &= 'subAgentThreadSpawn' in params.get('sourceKinds', [])
                    included &= not params.get('useStateDbOnly')
            rows = [thread] if included else []
            if state.get('managed') and not params.get('archived') and params.get('attachedToThreadId') == session_id:
                rows.append(side_thread)
            if not params.get('archived'):
                rows += [row for row in members.values() if 'parentThreadId' not in row
                         or 'parentThreadId' in params or any(
                             kind.startswith('subAgent') for kind in params.get('sourceKinds', [])
                         )]
            for field in ('attachedToThreadId', 'parentThreadId'):
                if field in params:
                    rows = [row for row in rows if row.get(field) == params[field]]
            result={'data':rows,'nextCursor':None}
        elif method=='thread/read':
            if params['threadId'] == state.get('absent_thread'):
                raise RuntimeError(f"thread not loaded: {params['threadId']}")
            if params.get('threadId') == 'side-fixture':
                thread = side_thread
            elif params.get('threadId') in members:
                tid = params['threadId']
                thread = members[tid].copy()
                thread['updatedAt'] = state['members'][tid].get('live_updated_at', thread['updatedAt'])
            elif 'read_cwd' in state:
                thread['cwd'] = state['read_cwd']
            result={'thread':thread}
        elif method=='thread/resume':
            if state.get('requires_parent'):
                raise RuntimeError('cannot resume an unloaded multi-agent v2 sub-agent through its parent; resume the parent first, or use thread/read to inspect it')
            writer_error=f"thread {params['threadId']} already has an active writer"
            if state.get('loaded') or state.get('reattach'):raise RuntimeError(writer_error)
            if state.get('archived'):raise RuntimeError('session is archived')
            if lock is None:
                lock=(home/'writer.lock').open('w')
                try:fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
                except BlockingIOError:lock.close();lock=None;raise RuntimeError(writer_error)
            result={'thread':thread,'cwd':state['cwd'],'runtimeWorkspaceRoots':[state['cwd']], 'sandbox':({'type':'workspaceWrite','writableRoots':[],'networkAccess':False,'excludeSlashTmp':False,'excludeTmpdirEnvVar':False} if state.get('profile')==':workspace' else {'type':'readOnly','networkAccess':False}),'model':'probe','modelProvider':'probe','approvalPolicy':'never','activePermissionProfile':({'id':state['profile']} if state.get('profile') else None)}
        elif method=='thread/settings/update':
            assert lock is not None
            if state.get('reject_update'):raise RuntimeError('injected update failure')
            state['cwd']=params['cwd']
            if state.get('fail_after_update'):state['profile']='test-profile'
            (home/'native.json').write_text(json.dumps(state));result={}
        elif method in ('thread/archive','thread/unarchive'):
            state['archived']=method=='thread/archive';(home/'native.json').write_text(json.dumps(state));result={}
        else:raise AssertionError('Forbidden operation '+method)
        print(json.dumps({'id':request['id'],'result':result}),flush=True)
    except RuntimeError as error:
        print(json.dumps({'id':request['id'],'error':{'code':-32600,'message':str(error)}}),flush=True)
