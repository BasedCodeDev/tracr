"""Relinking modal, cancellation, completion, startup recovery, and rediscovery."""
import json
from pathlib import Path
import sys
import tempfile
from pty_support import Terminal

binary=str(Path(sys.argv[1]).resolve())
fake=str(Path(__file__).with_name('relink_fake.py').resolve())


def open_recovery(terminal):
    terminal.expect_focus('Projects')
    terminal.action('Recover unlinked or unknown sessions')
    terminal.expect('Session recovery')
    terminal.expect('Unlinked ·')


def inspect_recovery_session(terminal):
    terminal.send(b'i')
    terminal.expect('Session information')
    terminal.send(b'\x1b[F')
    terminal.expect('Session ID session')
    terminal.send(b'i')
    terminal.wait(lambda: 'Session information' not in terminal.text())


with tempfile.TemporaryDirectory(prefix='tracr-relink-ui-') as tmp:
    root=Path(tmp);home=root/'codex';home.mkdir();new=root/'new folder';new.mkdir()
    (new/'.aiproj').mkdir()
    (new/'.aiproj/project').write_text('version = 1\n')
    old=root/'missing';state=root/'state'
    (home/'native.json').write_text(json.dumps({'cwd':str(old),'archived':False,'profile':':workspace'}))
    env={'PATH':'/usr/bin:/bin','HOME':str(root),'XDG_STATE_HOME':str(state),
         'GIT_CEILING_DIRECTORIES':str(root)}
    command=[binary,'--codex-home',str(home),'--codex-bin',fake,str(old)]
    t=Terminal(command,env,start_tab=None)
    try:
        t.expect_focus('Projects')
        t.expect('Folder not found')
        t.expect_action('Inspect/recover relocation', False)
        t.send(b'u?');t.expect('Actions & shortcuts')
        assert 'Inspect/recover relocation' not in t.text()
        t.send(b'\x1b');t.wait(lambda:'Actions & shortcuts' not in t.text())
        assert 'No unfinished relocations' not in t.text()
        t.resize(24, 36)
        t.expect('? Actions')
        t.resize(80, 240)
        open_recovery(t)
        inspect_recovery_session(t)
        t.send(b'\r');t.expect('Review move')
        t.send(b'\t'+str(new/'absent').encode()+b'\r')
        t.expect('accessible directory');t.expect('new folder/absent')
        t.send(b'\x15'+str(new).encode()+b'\r')
        t.expect('Enter confirms');t.expect('Permissions: Workspace')
        assert json.loads((home/'native.json').read_text())['cwd']==str(old)
        t.send(b'\x1b');t.expect('Review move');t.expect('new folder')
        assert json.loads((home/'native.json').read_text())['cwd']==str(old)
        t.resize(24, 36);t.expect('Review move')
        t.resize(10, 24);t.expect('Enlarge terminal')
        t.resize(80, 240);t.expect('Review move')
        t.send(b'\x15\x1b[200~'+str(new).encode()+b'\x1b[201~\r');t.expect('Enter confirms')
        # At this size the recovery dialog covers the workspace status line.
        t.resize(24,80);t.expect('Enter confirms')
        t.send(b'\r');t.expect('Session recovery')
        t.expect('Session relinked and verified.')
        # The full destination may wrap across rows, including inside a path component.
        def recovery_status():
            rows = [t.line(row, 1, 79) for row in range(1, 23)]
            return ''.join(''.join(rows).split())
        expected = f'Session relinked and verified. Destination: {new}'
        t.wait(lambda: ''.join(expected.split()) in recovery_status())
        t.wait(lambda:'Unlinked ·' not in t.text())
        t.send(b'\x1b')
        t.wait(lambda:'Session recovery' not in t.text())
        t.expect_focus('Projects')
        assert json.loads((home/'native.json').read_text())['cwd']==str(new)
        t.finish()
    finally:t.close()
    reopened=Terminal([binary,'--codex-home',str(home),'--codex-bin',fake,str(new)],env)
    try:
        reopened.inspect('ID: session')
        assert 'Unlinked' not in reopened.text()
        reopened.expect_action('Inspect/recover relocation', False)
        journal=next((state/'tracr/relocations').glob('*.json'))
        data=json.loads(journal.read_text());data['phase']='verifying';journal.write_text(json.dumps(data))
        reopened.action('Refresh sessions');reopened.expect_action('Inspect/recover relocation')
        data['phase']='complete';journal.write_text(json.dumps(data))
        reopened.action('Refresh sessions');reopened.expect_action('Inspect/recover relocation', False)
        reopened.expect_focus('Search')
        assert 'Inspect/recover relocation' not in reopened.text()
        assert 'No unfinished relocations' not in reopened.text()
        data['phase']='rejected';journal.write_text(json.dumps(data))
        reopened.action('Refresh sessions');reopened.send(b'?');reopened.expect('Actions & shortcuts')
        assert 'Inspect/recover relocation' not in reopened.text()
        reopened.send(b'\x1b');reopened.wait(lambda:'Actions & shortcuts' not in reopened.text())
        reopened.finish()
    finally:reopened.close()
    journals=list((state/'tracr/relocations').glob('*.json'));assert len(journals)==1
    data=json.loads(journals[0].read_text());data['phase']='verifying';journals[0].write_text(json.dumps(data))
    command[-1]=str(new)
    t=Terminal(command,env,start_tab=None)
    try:
        t.expect_focus('Sessions')
        t.expect('unfinished relocation')
        t.finish()
    finally:t.close()
    t=Terminal(command[:-1],env,start_tab=None)
    try:
        t.expect_focus('Projects')
        t.expect('unfinished relocation')
        t.action('Inspect/recover relocation')
        # The action label also appears in the menu and the underlying status line.
        t.expect('>[ Continue recovery ]')
        t.send(b'\r');t.expect('Session relinked and verified.')
        t.expect_action('Inspect/recover relocation', False)
        t.finish()
    finally:t.close()
    t=Terminal(command,env)
    try:
        t.inspect('ID: session')
        t.finish()
    finally:t.close()
    requests=(home/'requests.jsonl').read_text()
    assert 'turn/start' not in requests
    assert json.loads(journals[0].read_text())['phase']=='complete'
    child=new/('child-' + 'x' * 90);child.mkdir()
    (new/'sentinel').write_text('unchanged')
    t=Terminal([binary,'--codex-home',str(home),'--codex-bin',fake,str(new)],env)
    try:
        t.inspect('ID: session');t.action('Move session');t.expect('Review move')
        t.send(b'\t'+str(child).encode()+b'\r');t.expect('Enter confirms')
        t.expect('Project files stay where they are.')
        t.resize(24,80);t.expect('Enter confirms')
        t.send(b'\r');t.expect('Session relinked and verified.')
        t.expect_focus('Search')
        def workspace_text():
            return ''.join(t.line(row, 3, 77).strip() for row in range(2, 22))
        t.wait(lambda: ''.join(str(child).split()) in ''.join(workspace_text().split()))
        assert json.loads((home/'native.json').read_text())['cwd']==str(child)
        assert (new/'sentinel').read_text()=='unchanged'
        t.finish()
    finally:t.close()
    print('relink input, preview, cancel, confirmation, rediscovery and recovery: passed')

# Failures remain explicit dialogs, with safe rejection distinct from uncertain mutation.
for uncertain in (False, True):
    with tempfile.TemporaryDirectory(prefix='tracr-relink-error-') as tmp:
        root=Path(tmp);home=root/'codex';home.mkdir();new=root/'new';new.mkdir()
        old=root/'missing';state=root/'state'
        native={'cwd':str(old),'archived':False}
        native.update({'fail_after_update':True} if uncertain else {'profile':'test-profile'})
        (home/'native.json').write_text(json.dumps(native))
        env={'PATH':'/usr/bin:/bin','HOME':str(root),'XDG_STATE_HOME':str(state),
         'GIT_CEILING_DIRECTORIES':str(root)}
        copier=root/'wl-copy'
        copier.write_text("#!/usr/bin/python3\nimport json,os,sys,time\ntext=sys.stdin.read()\ntime.sleep(.2)\nwith open(os.environ['COPY_CAPTURE'],'a') as f:f.write(json.dumps(text)+'\\n')\n")
        copier.chmod(0o755)
        capture=root/'copies.jsonl'
        env.update({'PATH':str(root)+':/usr/bin:/bin','WAYLAND_DISPLAY':'tracr-test','COPY_CAPTURE':str(capture)})
        command=[binary,'--codex-home',str(home),'--codex-bin',fake,str(old)]
        t=Terminal(command,env,start_tab=None)
        try:
            open_recovery(t)
            inspect_recovery_session(t)
            t.send(b'\r');t.expect('Review move')
            t.send(b'\t'+str(new).encode()+b'\r')
            if uncertain:
                t.expect('Enter confirms');t.send(b'\r')
            t.expect('! Relink failed')
            t.expect('Esc close')
            if uncertain:
                t.expect('Relink needs recovery');t.expect('folder may already have changed')
                assert 'folder was not changed' not in t.text()
            else:
                t.expect("Couldn't relink session");t.expect('did not change')
                t.expect('not supported for relinking')
            t.expect('c Copy message');t.send(b'cc');t.expect('Message copied')
            reports=[json.loads(line) for line in capture.read_text().splitlines()]
            assert len(reports)==1
            report=reports[0]
            assert str(old) in report and str(new) in report and 'Technical details:' in report
            assert '\n\n' in report and 'Enter/Esc' not in report and '┃' not in report
            t.resize(12,36);t.expect('! Relink failed');t.expect('Esc close')
            t.expect('c Copy message')
            t.send(b'\x1b[6~');t.expect('Esc close')
            t.send(b'c');t.wait(lambda:len(capture.read_text().splitlines())==2)
            assert json.loads(capture.read_text().splitlines()[1])==report
            t.expect('Message copied')
            t.send(b'\x1b[H');t.resize(80,240);t.expect('! Relink failed')
            t.send(b'\x1b' if uncertain else b'\r')
            t.wait(lambda: '! Relink failed' not in t.text())
            t.send(b'\x1b')
            t.wait(lambda: 'Session recovery' not in t.text())
            if uncertain:t.expect_action('Inspect/recover relocation')
            else:t.expect_action('Inspect/recover relocation', False)
            t.finish()
        finally:t.close()
        if uncertain:
            journal=json.loads(next((state/'tracr/relocations').glob('*.json')).read_text())
            assert journal['phase']=='changing-directory',journal
            assert journal['failure']['kind']=='PermissionProfile'
        else:assert not list((state/'tracr/relocations').glob('*.json'))
        assert json.loads((home/'native.json').read_text())['cwd']==str(new if uncertain else old)
        requests=(home/'requests.jsonl').read_text()
        if not uncertain:assert 'thread/settings/update' not in requests
        # A rejected attempt is terminal, not unfinished recovery on restart.
        t=Terminal(command[:-1] if uncertain else command,env,start_tab=None)
        try:
            t.expect_focus('Projects')
            if uncertain:
                t.expect('unfinished relocation')
                t.expect_action('Inspect/recover relocation')
            else:
                t.expect_action('Inspect/recover relocation', False)
                open_recovery(t)
                inspect_recovery_session(t)
                t.send(b'\x1b')
                t.wait(lambda: 'Session recovery' not in t.text())
            t.finish()
        finally:t.close()
print('persistent rejection and recovery dialogs: passed')
