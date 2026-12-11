"""Opt-in live-status acceptance: real daemon, separate owner, local scripted model.
No credentials or model inference. Run with tracr and Codex executable paths.
"""
import base64
import http.server
import importlib.util
import itertools
import json
import os
from pathlib import Path
import queue
import struct
import socket
from types import SimpleNamespace
import subprocess
import sys
import threading
import time
from real_check import stop_selected_session
from pty_support import Terminal

ROOT=Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'scripts'))
from diagnostics import run_cli, scratch_dir
spec=importlib.util.spec_from_file_location('probe', ROOT/'scripts/probe_codex_relocation.py')
probe=importlib.util.module_from_spec(spec);spec.loader.exec_module(probe)

class Owner:
    def __init__(self, codex, env, *, standalone=False, endpoint=None):
        self.sock = None
        if standalone:
            self.p = subprocess.Popen([codex, 'app-server', '--stdio'], env=env,
                                      stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                      stderr=subprocess.DEVNULL)
        else:
            self.sock=socket.socket(socket.AF_INET if endpoint else socket.AF_UNIX,socket.SOCK_STREAM)
            self.sock.settimeout(8)
            control = Path(env['CODEX_HOME']) / 'app-server-control/app-server-control.sock'
            # Checkout-local fixture homes can exceed sockaddr_un's path limit.
            # A directory descriptor keeps the same endpoint without changing cwd.
            if endpoint:
                self.sock.connect(endpoint)
            else:
                directory = os.open(control.parent, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    self.sock.connect(f'/proc/self/fd/{directory}/{control.name}')
                finally:
                    os.close(directory)
            self.p=SimpleNamespace(stdin=self.sock.makefile('wb'),stdout=self.sock.makefile('rb'))
        self.q=queue.Queue();self.seq=0
        if self.sock:
            key=base64.b64encode(os.urandom(16)).decode()
            self.p.stdin.write(f'GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n'.encode());self.p.stdin.flush()
        def read():
            try:
                if not self.sock:
                    for line in self.p.stdout:
                        self.q.put(json.loads(line))
                    return
                header=b''
                while not header.endswith(b'\r\n\r\n'):
                    data=self.p.stdout.read(1)
                    if not data: raise RuntimeError('proxy handshake closed')
                    header+=data
                assert b'101 Switching Protocols' in header, header
                while True:
                    prefix=self.p.stdout.read(2)
                    if not prefix: break
                    length=prefix[1]&127
                    if length==126:length=struct.unpack('!H',self.p.stdout.read(2))[0]
                    if length==127:length=struct.unpack('!Q',self.p.stdout.read(8))[0]
                    data=self.p.stdout.read(length)
                    if prefix[0]&15==1:self.q.put(json.loads(data))
            except Exception as error:self.q.put(error)
            finally:self.q.put(None)
        self.reader=threading.Thread(target=read,daemon=True);self.reader.start()
        try:
            self.call('initialize',{'clientInfo':{'name':'tracr_status_owner','version':'0.2'},'capabilities':{'experimentalApi':True}})
            self.send({'method':'initialized'})
            if self.sock:
                self.sock.settimeout(None)  # RPC deadlines are enforced by the queue.
        except BaseException:
            self.close();raise
    def send(self, message):
        data=json.dumps(message).encode()
        if not self.sock:
            self.p.stdin.write(data+b'\n');self.p.stdin.flush()
            return
        mask=os.urandom(4)
        prefix=bytes([129,128|len(data)]) if len(data)<126 else bytes([129,254])+struct.pack('!H',len(data))
        self.p.stdin.write(prefix+mask+bytes(v^mask[i%4] for i,v in enumerate(data)));self.p.stdin.flush()
    def call(self, method, params):
        self.seq+=1;id=self.seq
        self.send({'id':id,'method':method,'params':params})
        deadline=time.monotonic()+8
        while time.monotonic()<deadline:
            result=self.q.get(timeout=max(.01,deadline-time.monotonic()))
            if result is None or isinstance(result,Exception):raise RuntimeError(str(result))
            if result.get('id')==id and 'method' not in result:
                if 'error' in result:raise RuntimeError(str(result['error']))
                return result['result']
        raise RuntimeError('owner RPC timeout')
    def next_request(self, method):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            result = self.q.get(timeout=max(.01, deadline-time.monotonic()))
            if result is None or isinstance(result, Exception):
                raise RuntimeError(str(result))
            if result.get('method') == method and 'id' in result:
                return result
        raise RuntimeError(f'No Codex request for {method}')
    def close(self):
        if self.sock:
            try:self.sock.shutdown(socket.SHUT_RDWR)
            except OSError:pass
        self.p.stdin.close()
        if not self.sock:
            try:self.p.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.p.kill()
                self.p.wait()
        self.p.stdout.close()
        if self.sock:self.sock.close()


def main():
    binary,codex=(str(Path(p).resolve()) for p in sys.argv[1:])
    home=Path(scratch_dir(prefix='tracr-real-status-'))
    env=probe.environment(home);env['PATH']='/usr/bin:/bin'
    env['GIT_CEILING_DIRECTORIES'] = str(home)
    release=threading.Event()
    received=threading.Event()
    finish=threading.Event()
    responses=itertools.count()
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self,*args):pass
        def do_GET(self):
            self.send_response(200);self.end_headers();self.wfile.write(b'{"data":[]}')
        def do_POST(self):
            self.rfile.read(int(self.headers.get('Content-Length','0')))
            received.set()
            release.wait(30)
            serial=next(responses)
            if finish.is_set():
                item={'type':'message','id':f'msg_{serial}','role':'assistant','status':'completed','content':[{'type':'output_text','text':'Finished.','annotations':[]}]}
            else:
                item={'type':'function_call','id':f'fc_{serial}','call_id':f'call_{serial}','name':'request_user_input','arguments':json.dumps({'questions':[{'id':'choice','header':'Test','question':'Synthetic status test?','options':[{'label':label,'description':f'Choice {label}'} for label in ('One','Two','Three')]}]})}
            events=[('response.created',{'response':{'id':f'resp_{serial}','status':'in_progress','output':[]}}),('response.output_item.done',{'output_index':0,'item':item}),('response.completed',{'response':{'id':f'resp_{serial}','status':'completed','output':[item],'usage':{'input_tokens':1,'output_tokens':1,'total_tokens':2}}})]
            self.send_response(200);self.send_header('Content-Type','text/event-stream');self.end_headers()
            for event,data in events:
                data['type']=event
                try:self.wfile.write(f'event: {event}\ndata: {json.dumps(data)}\n\n'.encode());self.wfile.flush()
                except BrokenPipeError:break
    server=http.server.ThreadingHTTPServer(('127.0.0.1',0),Handler)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    config=home/'codex/config.toml'
    launch_project = home / 'new-session-project'
    launch_project.mkdir()
    (launch_project / '.aiproj').mkdir()
    (launch_project / '.aiproj/project').write_text('version = 1\n')
    config.write_text(
        config.read_text().replace('http://127.0.0.1:1/v1', f'http://127.0.0.1:{server.server_port}/v1')
        + f'\n[projects."{launch_project}"]\ntrust_level = "trusted"\n'
    )
    project=home/'project';project.mkdir()
    daemon_log=(home/'daemon.log').open('w')
    daemon=subprocess.Popen([codex,'app-server','--listen','unix://'],env=env,cwd=home,stdout=daemon_log,stderr=daemon_log)
    owner=None;terminal=None;standalone=None;observer=None;results=[]
    try:
        # The owned daemon binds its home-specific rendezvous before a proxy can connect.
        deadline=time.monotonic()+10
        while not (home/'codex/app-server-control/app-server-control.sock').exists():
            assert time.monotonic()<deadline, 'daemon did not bind socket'
            time.sleep(.1)
        for _ in range(1):
            try:owner=Owner(codex,env);break
            except (RuntimeError,queue.Empty):
                if daemon.poll() is not None:raise RuntimeError('daemon exited: '+(home/'daemon.log').read_text()[-2000:])
                time.sleep(.1)
        assert owner is not None
        thread=owner.call('thread/start',{'cwd':str(project),'modelProvider':'probe','model':'probe','approvalPolicy':'never','sandbox':'read-only'})['thread']
        turn=owner.call('turn/start',{'threadId':thread['id'],'input':[{'type':'text','text':'Synthetic local status test.','text_elements':[]}], 'collaborationMode':{'mode':'plan','settings':{'model':'probe','reasoning_effort':None,'developer_instructions':None}}})['turn']
        assert received.wait(15),'scripted model did not receive request'
        terminal=Terminal([binary,'--codex-home',str(home/'codex'),'--codex-bin',codex,str(project)],env)
        terminal.expect('Running');results.append('running')
        release.set()
        terminal.expect('Input');results.append('waiting for input')
        owner.call('turn/interrupt',{'threadId':thread['id'],'turnId':turn['id']})
        terminal.wait(lambda:'Input' not in terminal.text() and 'Running' not in terminal.text());results.append('Idle')
        terminal.finish();assert daemon.poll() is None;
        status = owner.call('thread/read', {'threadId':thread['id'],'includeTurns':False})['thread']['status']['type']
        assert status == 'idle', status
        results.append('shared daemon survives browser exit')
        owner.call('thread/unsubscribe', {'threadId': thread['id']})
        terminal.close()
        terminal = None

        release.clear()
        received.clear()
        local_project=home/'standalone-project';local_project.mkdir()
        standalone=Owner(codex,env,standalone=True)
        local_thread=standalone.call('thread/start',{'cwd':str(local_project),'modelProvider':'probe','model':'probe','approvalPolicy':'never','sandbox':'read-only'})['thread']
        standalone.call('turn/start',{'threadId':local_thread['id'],'input':[{'type':'text','text':'Standalone input status test.','text_elements':[]}], 'collaborationMode':{'mode':'plan','settings':{'model':'probe','reasoning_effort':None,'developer_instructions':None}}})
        assert received.wait(15)
        command=[binary,'--codex-home',str(home/'codex'),'--codex-bin',codex,str(local_project)]
        terminal=Terminal(command,env)
        terminal.expect('Running')
        release.set()
        question=standalone.next_request('item/tool/requestUserInput')
        assert len(question['params']['questions'][0]['options']) == 3
        assert owner.call('thread/read', {'threadId':local_thread['id'],'includeTurns':False})['thread']['status']['type'] == 'notLoaded'
        observer=Terminal(command,env)
        for window in (terminal, observer):
            window.expect('Input')
            assert b'\x1b[38;2;255;165;0;' in window.output or b'\x1b[38;2;255;165;0m' in window.output
        finish.set()
        standalone.send({'id':question['id'],'result':{'answers':{'choice':{'answers':['One']}}}})
        for window in (terminal, observer):
            window.wait(lambda: 'Finished' in window.text() and 'Input' not in window.text())
        standalone.close()
        standalone=None
        for window in (terminal, observer):
            window.expect('Unloaded')
            window.finish()
            window.close()
        terminal=None;observer=None
        results.append('standalone running, three-option prompt, answer, idle and release visible in two windows')

        release.clear()
        received.clear()
        finish.set()
        launch_command = [binary, '--codex-home', str(home / 'codex'),
                          '--codex-bin', codex, str(launch_project)]
        terminal = Terminal(launch_command, env)
        terminal.expect_focus('Sessions')
        terminal.create_session()
        terminal.expect('OpenAI Codex')
        terminal.expect('probe default')
        terminal.send(b'Synthetic Tracr launch status test.')
        terminal.expect('Synthetic Tracr launch status test.')
        # Let Codex's paste-burst detector settle before submitting the text.
        submit_after = time.monotonic() + .5
        terminal.wait(lambda: time.monotonic() >= submit_after)
        terminal.send(b'\r')
        terminal.wait(received.is_set)
        terminal.send(b'\x02')  # Background Codex and inspect the same browser's session list.
        terminal.expect('Running')
        terminal.expect('Synthetic Tracr launch status test.')
        observer = Terminal([binary, '--codex-home', str(home / 'codex'),
                             '--codex-bin', codex, str(launch_project)], env)
        for window in (terminal, observer):
            window.expect('Running')
            window.send(b'\x1b~')
            window.expect('Activity panel (')
            window.expect('Running ·')
        ids = owner.call('thread/loaded/list', {'limit': 100})['data']
        loaded = [
            owner.call('thread/read', {'threadId': thread_id, 'includeTurns': False})['thread']
            for thread_id in ids
        ]
        launched, = (session for session in loaded
                     if session['cwd'] == str(launch_project)
                     and session['preview'] == 'Synthetic Tracr launch status test.')
        assert launched['status'] == {'type': 'active', 'activeFlags': []}
        settings, = (
            row['payload']['thread_settings']
            for row in map(json.loads, Path(launched['path']).read_text().splitlines())
            if row['type'] == 'event_msg' and row['payload']['type'] == 'thread_settings_applied'
        )
        assert settings['approval_policy'] == 'on-request'
        assert settings['approvals_reviewer'] == 'auto_review'
        results.append('new session visible live with automatic approval review')
        def rendered_rows(window):
            window.text()
            rows, cols = window.dimensions
            return (''.join(window.cells.get((row, col), ' ') for col in range(cols))
                    for row in range(rows))

        def expect_row(window, title, status):
            def matches():
                for line in rendered_rows(window):
                    before, match, _ = line.rpartition(title)
                    if match and (status is None or status + ' ·' in before):
                        return True
                return False
            window.wait(matches)

        expect_row(terminal, 'Synthetic Tracr launch status test.', 'Running')
        expect_row(observer, 'Synthetic Tracr launch status test.', 'Running')
        observer.send(b'\x1b')
        observer.wait(lambda: 'Activity panel (' not in observer.text())
        observer.send(b'\x1b1')
        observer.expect_focus('Projects')
        expect_row(observer, 'Synthetic Tracr launch status test.', None)
        expect_row(observer, 'Synthetic Tracr launch status test.', 'Running')

        name = 'Renamed live session'
        owner.call('thread/name/set', {'threadId': launched['id'], 'name': name})
        expect_row(terminal, f'{name}', 'Running')
        expect_row(observer, f'{name}', None)
        expect_row(observer, name, 'Running')
        results.append('first-prompt title, rename and activity match across windows')

        release.set()
        expect_row(terminal, f'{name}', 'Finished')
        # Release the inspecting owner's subscription before testing UI-owned Stop.
        owner.call('thread/unsubscribe', {'threadId': launched['id']})
        stop_selected_session(terminal)
        assert owner.call('thread/read', {'threadId': launched['id'], 'includeTurns': False})['thread']['status']['type'] == 'notLoaded'
        terminal.send(b'\x1b2')
        terminal.workspace_tab('Search')
        terminal.action('Refresh sessions')
        terminal.expect(name)
        terminal.inspect(f"ID: {launched['id']}")
        terminal.send(b'\r')
        terminal.expect('OpenAI Codex')
        terminal.expect('Finished.')
        expect_row(observer, f'{name}', None)

        # The same resumed PTY switches to a different Codex thread. Its
        # previous conversation is now an inventory row and can resume anew.
        slash = ''
        for letter in '/new':
            slash += letter
            terminal.send(letter.encode())
            terminal.wait(lambda: any(line.strip() == '› ' + slash for line in rendered_rows(terminal)))
        terminal.send(b'\r')
        location_prompt = 'Where should the new conversation run?'
        terminal.wait(lambda: location_prompt in terminal.text()
                      or 'Finished.' not in terminal.text())
        if location_prompt in terminal.text():
            terminal.send(b'\r')
            terminal.wait(lambda: location_prompt not in terminal.text()
                          and 'Finished.' not in terminal.text())
        expect_row(observer, 'Untitled · new-session-project', None)
        received.clear()
        release.clear()
        terminal.send(b'Switched Codex conversation.')
        terminal.expect('› Switched Codex conversation.')
        submit_after = time.monotonic() + .5
        terminal.wait(lambda: time.monotonic() >= submit_after)
        terminal.send(b'\r')
        terminal.wait(received.is_set)
        expect_row(observer, 'Switched Codex conversation.', None)
        expect_row(observer, 'Switched Codex conversation.', 'Running')
        terminal.send(b'\x02')
        terminal.expect_focus('Sessions')
        assert 'Open here · Enter Open' not in terminal.text()
        terminal.send(b'\x1b~')
        terminal.expect('Activity panel (1)')
        expect_row(terminal, 'Switched Codex conversation.', 'Running')
        assert f'Running · {name}' not in terminal.text()
        results.append('resumed terminal title and activity follow an in-terminal switch')
        result={'status':'passed','checks':results,'evidence':str(home)}
        (home/'results.json').write_text(json.dumps(result,indent=2)+'\n')
        print(json.dumps(result))
    finally:
        release.set()
        if observer:
            (home/'observer.bin').write_bytes(observer.output);observer.close()
        if terminal:
            (home/'terminal.bin').write_bytes(terminal.output);terminal.close()
        if standalone:standalone.close()
        if owner:owner.close()
        daemon.terminate()
        try:daemon.wait(timeout=10)
        except subprocess.TimeoutExpired:daemon.kill();daemon.wait()
        server.shutdown();server.server_close();daemon_log.close()
        print('Real status scratch:',home)

if __name__=='__main__':run_cli(main)
