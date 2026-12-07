"""Linux PTY acceptance checks against a compiled tracr, without inference or real homes.
Run: python tests/fixtures/app-server/resume_check.py target/debug/tracr
"""
import fcntl
import json
import os
from pathlib import Path
from pty_support import Terminal, terminal_runtime
import pty
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time

binary = str(Path(sys.argv[1]).resolve())
fake = str(Path(__file__).with_name('fake.py').resolve())
for action in ('normal', 'nonzero', 'ctrl-c', 'sigterm', 'kill-timeout', 'reload'):
    with tempfile.TemporaryDirectory(prefix='tracr resume $ ') as directory:
        home = Path(directory)
        import shutil
        executable = home / 'fake'
        shutil.copyfile(fake, executable)
        executable.chmod(0o755)
        (home / 'resume').mkdir()
        (home / 'listed').mkdir()
        (home / 'fake.json').write_text(json.dumps({'resume_exit': 7 if action == 'nonzero' else 0, 'ignore_term': action == 'kill-timeout'}))
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 80, 240, 0, 0))
        original = termios.tcgetattr(slave)
        def setup():
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
        command = [binary, '--codex-home', directory, '--codex-bin', str(executable), str(home / 'listed')]
        child = subprocess.Popen(command,
                                 stdin=slave, stdout=slave, stderr=slave, preexec_fn=setup,
                                 env={**{k: v for k, v in os.environ.items() if k != 'NO_COLOR'}, 'XDG_STATE_HOME': str(home/'state'), 'XDG_RUNTIME_DIR': terminal_runtime(), 'TERM': 'xterm-256color', **({'TRACR_DEV_CONTROL': directory} if action == 'reload' else {})})
        output = bytearray()
        screen = Terminal.__new__(Terminal)
        screen.output = output
        def wait(predicate):
            deadline = time.monotonic() + 12
            while not predicate():
                if time.monotonic() > deadline:
                    raise AssertionError(f'{action} timeout: {screen.text()[-2500:]}')
                if select.select([master], [], [], .05)[0]:
                    output.extend(os.read(master, 65536))
        try:
            wait(lambda: screen.workspace_visible())
            wait(lambda: screen.mode_focused('Sessions'))
            wait(lambda: 'Task first' in screen.text())
            # Wait for discovery and detail readiness before resuming.
            wait(lambda: (home / 'requests.jsonl').exists() and 'thread/read' in (home / 'requests.jsonl').read_text())
            os.write(master,b'?')
            wait(lambda: 'Actions & shortcuts' in screen.text())
            os.write(master,b'Session information\r')
            wait(lambda: "Folder differs from Codex's current resume destination." in screen.text())
            os.write(master,b'i')
            wait(lambda: 'Session information' not in screen.text())
            session_id = 'first'
            if action == 'normal':
                os.write(master, b'second\r')
                wait(lambda: 'Session folder changed' in screen.text())
                assert not (home / 'launch.json').exists()
                wait(lambda: "Folder differs from Codex's current resume destination." in screen.text())
                os.write(master,b'\x1b[F')
                wait(lambda: 'Session ID second' in screen.text())
                os.write(master,b'i')
                wait(lambda: 'Session folder changed' not in screen.text())
                session_id = 'second'
            os.write(master, b'\r')
            wait(lambda: (home / 'launch.json').exists())
            launch = json.loads((home / 'launch.json').read_text())
            assert launch['foreground'], launch
            assert launch['cwd'] == str(home / 'resume'), launch
            assert launch['args'] == ['resume', '--cd', str(home / 'resume'), '-c',
                                      'tui.terminal_title=["session-id"]', '--', session_id], launch
            assert launch['home'] == directory
            if action == 'reload':
                (home / 'request').touch()
                time.sleep(1)
                assert child.poll() is None
                assert not (home / 'ack').exists()
                os.kill(launch['pid'], 0)  # Active Codex must survive the request.
                os.write(master, b'x')
            elif action in ('sigterm', 'kill-timeout'):
                child.send_signal(signal.SIGTERM)
            else:
                return_mark=len(output)
                os.write(master, b'\x03' if action == 'ctrl-c' else b'x')
                if action in ('nonzero', 'ctrl-c'):
                    wait(lambda: 'Session exited' in screen.text())
                    os.write(master, b'\x1b')
                    wait(lambda: 'Session exited' not in screen.text())
                wait(lambda: os.tcgetpgrp(master) == child.pid)
                # Wait for refreshed browser before quitting.
                wait(lambda: len(output) > return_mark and screen.mode_focused('Projects'))
                if action == 'normal':
                    # The exit returns to Projects, and Sessions remains available.
                    os.write(master, b'\x1b2')
                    wait(lambda: screen.mode_focused('Sessions'))
                os.write(master, b'\x03')
            wait(lambda: child.poll() is not None)
            assert child.returncode == (75 if action == 'reload' else 0), bytes(output)
            if action == 'reload':
                assert (home / 'ack').exists()
            assert termios.tcgetattr(slave) == original, 'terminal attributes not restored'
            if action in ('sigterm', 'kill-timeout'):
                os.kill(launch['pid'], 0)
                reopened = Terminal(command)
                try:
                    reopened.send(b'\x1b~')
                    reopened.expect('Activity panel (')
                    reopened.expect('Task')
                    reopened.send(b'\r')
                    reopened.expect('FAKE CODING SESSION')
                    reopened.send(b'x')
                    reopened.wait(lambda: not Path(f"/proc/{launch['pid']}").exists())
                    reopened.expect_focus('Projects')
                    reopened.send(b'\x1b~')
                    reopened.expect('No open sessions')
                    reopened.send(b'\x1b')
                    reopened.wait(lambda: 'Activity panel (' not in reopened.text())
                    reopened.finish()
                finally:
                    reopened.close()
            assert not Path(f"/proc/{launch['pid']}").exists(), 'resume child survived explicit close'
            print(action + ': passed')
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    child.kill()
            child.wait()
            os.close(master)
            os.close(slave)
