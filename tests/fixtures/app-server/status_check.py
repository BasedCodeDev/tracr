"""Polling, transition and disconnect acceptance using a scripted WebSocket proxy."""
import fcntl
import json
import re
from pathlib import Path
import shutil
import sys
import tempfile
from pty_support import Terminal

binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-status-') as tmp:
    home = Path(tmp)
    (home/'listed').mkdir()
    (home/'resume').mkdir()
    (home/'config.toml').write_text('')
    fake=home/'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'),fake)
    fake.chmod(0o755)
    def settings(status, disconnect=False):
        value={'scroll_fixture':True, 'read_cwd':str(home/'listed'), 'live_enabled':True,'live_threads':{'first':status},'live_disconnect':disconnect}
        value['review_turns'] = [dict(id='done', status='completed', items=[
            dict(type='agentMessage', phase='final_answer',
                 text='# RESULT SUMMARY\n\n' + 'Review line.\n' * 42 + 'RESULT END')])]
        staging=home/'fake.tmp'
        staging.write_text(json.dumps(value))
        staging.replace(home/'fake.json')
    settings({'type':'active','activeFlags':[]})
    t=Terminal([binary,'--config',str(home/'config.toml'),'--codex-home',tmp,'--codex-bin',str(fake),str(home/'listed')])
    try:
        def spinner():
            match = re.search(r'([⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]) Running · Task first', t.text())
            return match and match[1]
        t.wait(spinner)
        initial = spinner()
        t.wait(lambda: spinner() and spinner() != initial)
        if sys.platform.startswith('linux'):
            # Keep the live daemon Running while a verified writer asks for input.
            locks, sessions = home/'thread-writer-locks', home/'sessions'
            locks.mkdir(exist_ok=True)
            sessions.mkdir(exist_ok=True)
            with (locks/'first.lock').open('w') as lock, (sessions/'rollout-test-first.jsonl').open('w') as log:
                fcntl.flock(lock, fcntl.LOCK_EX)
                def record(kind, **payload):
                    print(json.dumps(dict(type=kind, payload=payload)), file=log, flush=True)

                record('session_meta', id='first')
                record('event_msg', type='task_started')
                tool = 'request_user_input_async'
                record('response_item', type='function_call', name=tool, call_id='ask',
                       arguments=json.dumps(dict(questions=[dict(title='Continue?')])))
                record('response_item', type='function_call_output', call_id='ask',
                       output=json.dumps(dict(accepted=True)))
                t.expect('? Input')
                record('response_item', type='message', role='assistant', content=['x' * 1100000])
                answers = [dict(questionItemId=json.dumps([tool, 'ask', 0]), answer='Yes')]
                reply = '<send_user_message_question_reply>' + json.dumps(answers) + '</send_user_message_question_reply>'
                record('response_item', type='message', role='user', content=[dict(type='input_text', text=reply)])
                t.wait(spinner)
        settings({'type':'active','activeFlags':['waitingOnApproval']})
        t.expect('? Approval')
        t.send(b'first')
        t.expect_focus('Sessions')
        t.expect('Search:')
        t.wait(lambda: 'Approval · Task first' in t.text()
               and 'Task second' not in t.text())
        t.send(b'\x15')
        t.expect_focus('Sessions')
        settings({'type':'idle'})
        t.wait(lambda:'Approval' not in t.text() and 'Running' not in t.text())
        # Opening a finished session, passing through it and returning leave
        # the reply unread. Escape acknowledges without reaching the child.
        t.expect('✓ Finished')
        t.inspect('ID: first')
        t.send(b'\r')
        prompt = 'Esc Back to chat'
        t.expect(prompt)
        t.expect('COMPOSER')
        t.expect('What to review')
        t.expect('RESULT SUMMARY')
        assert '# RESULT SUMMARY' not in t.text()
        t.send(b'\x1b[6~' * 4)
        t.expect('RESULT END')
        t.send(b'blocked\x1b[200~paste\x1b[201~\x1b[<64;20;10M')
        t.send(b'\x1b2')
        t.expect_focus('Sessions')
        t.wait(lambda: prompt not in t.text())
        t.expect('✓ Finished')
        t.send(b'\x1b')
        t.expect(prompt)
        t.wait(lambda: not t.workspace_visible())
        t.send(b'\x1b[O')
        t.wait(lambda: prompt not in t.text())
        t.send(b'\x1b[I')
        t.expect(prompt)
        t.expect('RESULT END')
        requests = (json.loads(line) for line in (home/'requests.jsonl').read_text().splitlines())
        assert sum(r['method'] == 'thread/turns/list' for r in requests) == 1
        t.send(b'\x1b')
        t.wait(lambda: prompt not in t.text())
        t.expect('COMPOSER')
        t.send(b'a')
        inputs = home/'terminal-input.bin'
        t.wait(lambda: inputs.exists() and inputs.read_bytes().endswith(b'a'))
        assert inputs.read_bytes() == b'a', inputs.read_bytes()
        t.send(b'\x1b2')
        t.expect_focus('Sessions')
        t.expect('Idle')
        assert '✓ Finished' not in t.text()
        settings({'type':'notLoaded'})
        t.expect('Unloaded')
        settings({'type':'active','activeFlags':[]})
        t.expect('Running')
        settings({'type':'active','activeFlags':[]},True)
        t.expect('live status unavailable')
        t.expect('Unknown')
        t.wait(lambda:'Running' not in t.text())
        settings({'type':'active','activeFlags':['waitingOnUserInput']})
        t.expect('? Input')
        t.finish()
        methods={json.loads(line)['method'] for line in (home/'live_requests.jsonl').read_text().splitlines()}
        assert methods == {'initialize','initialized','thread/loaded/list','thread/read'}, methods
        print('live polling, status transitions, search, disconnect and reconnect: passed')
    finally:t.close()
