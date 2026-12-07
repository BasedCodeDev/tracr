"""Verify terminal attributes are restored when the compiled TUI exits."""
import os
import signal
import sys
import termios
import tempfile
from pathlib import Path
from pty_support import Terminal

binary, fixture = sys.argv[1:]
for action in ('q', 'ctrl-c', 'sigterm', 'reload'):
    control = tempfile.TemporaryDirectory(prefix='tracr-reload-test-')
    args = [binary, '--fixture', fixture]
    if action == 'q':
        args.append(control.name)
    env = dict(os.environ)
    if action == 'reload':
        env['TRACR_DEV_CONTROL'] = control.name
    terminal = Terminal(args, env, start_tab=None, size=(30, 120))
    try:
        terminal.expect_focus('Sessions' if action == 'q' else 'Projects')
        if action == 'reload':
            assert (Path(control.name) / 'ready').exists()
            (Path(control.name) / 'request').touch()
        elif action == 'sigterm':
            terminal.child.send_signal(signal.SIGTERM)
        else:
            terminal.send(b'q' if action == 'q' else b'\x03')
        terminal.wait(lambda: terminal.child.poll() is not None)
        assert terminal.child.returncode == (75 if action == 'reload' else 0), terminal.text()
        if action == 'reload':
            assert (Path(control.name) / 'ack').exists()
        assert termios.tcgetattr(terminal.slave) == terminal.original, 'terminal attributes not restored'
    finally:
        terminal.close()
        control.cleanup()
