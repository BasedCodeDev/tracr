"""Run test-only terminal guard failures; no production fault injection."""
import os
import sys
import termios
from pty_support import Terminal
for mode in ['error', 'panic']:
    # This child exits before rendering, so disable the startup prompt check.
    terminal = Terminal([sys.argv[1], '--ignored', '--exact', 'tui::cleanup_tests::guard_child', '--nocapture'],
                        {**os.environ, 'TRACR_TEST_CLEANUP': mode},
                        start_in_sessions=False, keep_project_prompt=True)
    try:
        terminal.wait(lambda: terminal.child.poll() is not None)
        assert terminal.child.returncode == 0, terminal.text()
        assert terminal.output.count(b"\x1b[>31u") == 2
        assert terminal.output.count(b"\x1b[<u") == 2
        assert terminal.output.rfind(b"\x1b[<u") < terminal.output.rfind(b"\x1b[?1049l")
        capture = b"\x1b[?1006h"
        release = b"\x1b[?1006l"
        assert terminal.output.count(capture) == 2
        assert terminal.output.count(release) == 2
        assert terminal.output.index(release) < terminal.output.rindex(capture)
        assert terminal.output.rindex(capture) < terminal.output.rindex(release)
        assert termios.tcgetattr(terminal.slave) == terminal.original
    finally:
        terminal.close()
