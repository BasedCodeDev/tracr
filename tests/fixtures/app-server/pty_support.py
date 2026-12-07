import atexit
import fcntl
import os
import pty
import re
import select
import signal
import socket
import struct
import subprocess
import termios
import time
import tempfile
import threading
from pathlib import Path

_runtime = None


def terminal_runtime():
    global _runtime
    if _runtime is None:
        # Codex readiness probes use the canonical AF_UNIX path.
        _runtime = tempfile.TemporaryDirectory(prefix='pty-')
        atexit.register(stop_terminal_host)
    return _runtime.name


def fixture_daemon(home):
    """Serve Codex readiness probes for a disposable linked checkout."""
    # The canonical socket path must fit Linux's AF_UNIX limit even when the
    # fixture places its Codex home several directories inside a worktree.
    ready = Path(terminal_runtime()) / 'ready.sock'
    if not ready.exists():
        listener = socket.socket(socket.AF_UNIX)
        listener.bind(str(ready))
        listener.listen()

        def accept_probes():
            while True:
                peer, _ = listener.accept()
                peer.close()

        threading.Thread(target=accept_probes, daemon=True).start()
    control = home / 'app-server-control'
    control.mkdir()
    (control / 'app-server-control.sock').symlink_to(ready)


def stop_terminal_host():
    # The isolated runtime contains only this fixture's host. Identify it
    # through the kernel credentials on its socket before signaling it.
    directory = Path(_runtime.name) / 'tracr'
    if directory.is_dir():
        fd = os.open(directory, os.O_DIRECTORY)
        try:
            with socket.socket(socket.AF_UNIX) as peer:
                try:
                    peer.connect(f'/proc/self/fd/{fd}/terminals.sock')
                except (FileNotFoundError, ConnectionRefusedError):
                    return
                credentials = peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
                pid, _, _ = struct.unpack('3i', credentials)
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                return
            deadline = time.monotonic() + 7
            while (directory / 'terminals.sock').exists() and time.monotonic() < deadline:
                time.sleep(.025)
        finally:
            os.close(fd)


MODE_ALIASES = {'Folders': 'Open Workspace', 'Search': 'Sessions'}


class Terminal:
    def __init__(self, command, env=None, *, start_tab='Sessions', keep_project_prompt=False,
                 size=(80, 240)):
        self.state = tempfile.TemporaryDirectory(prefix='tracr-pty-state-')
        self.master, self.slave = pty.openpty()
        self.resize(*size)
        self.original = termios.tcgetattr(self.slave)
        def setup():
            os.setsid()
            fcntl.ioctl(self.slave, termios.TIOCSCTTY, 0)
        self.child = subprocess.Popen(command, stdin=self.slave, stdout=self.slave, stderr=self.slave,
                                      preexec_fn=setup, env={**(env if env is not None else os.environ), 'XDG_RUNTIME_DIR': terminal_runtime(), 'XDG_STATE_HOME': ((env or {}).get('XDG_STATE_HOME') if (env or {}).get('XDG_STATE_HOME') != os.environ.get('XDG_STATE_HOME') else None) or self.state.name, 'TERM':'xterm-256color'})
        self.output = bytearray()
        # Unrelated fixtures decline setup even if Git discovery finishes after the first frame.
        self._startup_frame_pending = not keep_project_prompt
        self._auto_dismiss_project_prompt = not keep_project_prompt
        self._dismissing_project_prompt = False
        if start_tab:
            target = MODE_ALIASES.get(start_tab, start_tab)
            self.expect('╭ Workspace')
            self.wait(lambda: 'Opening workspace…' not in self.text())
            if target == 'Sessions' and '┏Open Workspace' in self.text():
                self.confirm_workspace()
            else:
                self.workspace_tab(target)

    def resize(self, rows, cols):
        changed = getattr(self, 'dimensions', None) != (rows, cols)
        self.dimensions = (rows, cols)
        offset = len(self.output) if hasattr(self, 'output') else 0
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack('HHHH', rows, cols, 0, 0))
        if hasattr(self, 'child') and changed:
            self.child.send_signal(signal.SIGWINCH)
            # Ratatui clears the screen when adopting new dimensions. Wait for
            # the completed redraw (cursor visibility follows the frame), not just
            # its initial clear, before sending keys. Old screen text can otherwise
            # satisfy expect() while SIGWINCH is still being processed.
            self.wait(lambda: re.search(rb'\x1b\[2J.*\x1b\[\?25[lh]', bytes(self.output[offset:]), re.S) is not None)
    def text(self):
        # Reconstruct cursor-addressed updates; stripping ANSI loses unchanged
        # characters when Ratatui redraws only differences.
        cells = {}; row = col = 0
        pattern = r'\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|[^\x1b]'
        for token in re.findall(pattern, self.output.decode(errors='replace')):
            if token.startswith('\x1b]'):
                continue
            if token.startswith('\x1b['):
                final = token[-1]
                numbers = [int(n) if n else 0 for n in token[2:-1].lstrip('?').split(';') if n.isdigit() or not n]
                if final in 'Hf':
                    row = max(0, (numbers[0] if numbers else 1)-1)
                    col = max(0, (numbers[1] if len(numbers)>1 else 1)-1)
                elif final == 'J' and numbers and numbers[0] in (2,3):
                    cells.clear()
                elif final == 'K':
                    for key in list(cells):
                        if key[0] == row and key[1] >= col:
                            del cells[key]
                elif final in 'ABCD':
                    amount = (numbers[0] if numbers else 1) or 1
                    if final == 'A': row = max(0,row-amount)
                    if final == 'B': row += amount
                    if final == 'C': col += amount
                    if final == 'D': col = max(0,col-amount)
            elif token == '\r': col = 0
            elif token == '\n': row += 1
            elif token == '\b': col = max(0,col-1)
            elif token.isprintable():
                cells[row,col] = token
                col += 1
        self.cells = cells
        rows = {}
        for (r,c), value in cells.items():
            rows.setdefault(r,{})[c] = value
        return re.sub(r'\s+', ' ', ' '.join(''.join(values.get(c,' ') for c in range(max(values)+1)) for r,values in sorted(rows.items())))
    def line(self, row, start=0, end=240):
        self.text()
        return ''.join(self.cells.get((row, col), ' ') for col in range(start, end))
    def expect_selected_commit(self, title, *, timeout=15):
        def selected():
            self.text()
            for row in range(self.dimensions[0]):
                line = ''.join(self.cells.get((row, col), ' ') for col in range(self.dimensions[1]))
                if '> ● ' in line and title in line:
                    return True
            return False
        self.wait(selected, timeout=timeout)

    def send(self, data):
        os.write(self.master, data)
    def wait(self, predicate, timeout=15):
        end = time.monotonic() + timeout
        while self._startup_frame_pending or self._dismissing_project_prompt or not predicate():
            if time.monotonic() > end:
                raise AssertionError(self.text()[-3000:])
            if select.select([self.master], [], [], .05)[0]:
                try:
                    data = os.read(self.master, 65536)
                except OSError as error:
                    if predicate():
                        return
                    raise RuntimeError('terminal closed before expected state') from error
                if not data:
                    if predicate():
                        return
                    raise RuntimeError('terminal EOF before expected state')
                self.output.extend(data)
                # A visible child cursor can be repositioned after the visibility
                # sequence. Once Escape is sent, inspect subsequent screen updates
                # until the prompt actually disappears.
                if self._dismissing_project_prompt or (
                        (self._startup_frame_pending or self._auto_dismiss_project_prompt)
                        and data.endswith((b'\x1b[?25l', b'\x1b[?25h'))):
                    screen = self.text()
                    if self._startup_frame_pending and '╭ Workspace' in screen:
                        self._startup_frame_pending = False
                    visible = 'Create agent project?' in screen
                    if visible and self._auto_dismiss_project_prompt and not self._dismissing_project_prompt:
                        self._startup_frame_pending = False
                        self._dismissing_project_prompt = True
                        self.send(b'\x1b')
                    elif self._dismissing_project_prompt and not visible:
                        self._dismissing_project_prompt = False
            elif self.child.poll() is not None and not predicate():
                raise RuntimeError(f'terminal process exited unexpectedly: {self.child.returncode}')
    def expect(self, text):
        self.wait(lambda: text in self.text())
    def drawer_focused(self):
        text = self.text()
        return "┏Open Workspace" in text or "┏Sessions" in text or "┏Git Worktrees" in text
    def activity_items(self):
        self.text()
        rows, cols = self.dimensions
        lines = [''.join(self.cells.get((y, x), ' ') for x in range(cols)) for y in range(rows)]
        for y, line in enumerate(lines):
            left = line.find('╭ Activity panel (')
            right = line.find('╮', left + 1)
            if left >= 0 and right > left:
                visible = []
                for row in lines[y + 1:]:
                    if row[left] != '│':
                        break
                    visible.append(row[left + 1:right])
                return visible
        return []
    def select_open_session(self, title):
        # Restrict matches to the panel, above the dimmed workspace.
        self.wait(lambda: any(title in row for row in self.activity_items()))
        self.send(b'\x1b[H')
        def sessions():
            return [row for row in self.activity_items() if ' · ' in row]
        self.wait(lambda: any('> ' in row for row in sessions()[:1]))
        offset = next(i for i, row in enumerate(sessions()) if title in row)
        self.send(b'\x1b[B' * offset)
        self.wait(lambda: any('> ' in row and title in row for row in self.activity_items()))
    def confirm_workspace(self):
        self.expect_focus('Open Workspace')
        self.send(b'\r')
        self.expect_focus('Sessions')

    def workspace_tab(self, tab):
        self.expect('╭ Workspace')
        tab = MODE_ALIASES.get(tab, tab)
        pane = 'Git Worktrees' if tab == 'Git' else tab
        if self.mode_focused(pane):
            return
        if tab == 'Open Workspace':
            retry_at = 0

            def chooser_is_open():
                nonlocal retry_at
                if self.mode_focused(pane):
                    return True
                if time.monotonic() >= retry_at:
                    self.send(b'\x1b1')
                    retry_at = time.monotonic() + .3
                return False

            self.wait(chooser_is_open)
            return

        retry_at = 0
        def select():
            nonlocal retry_at
            if self.mode_focused(pane):
                return True
            if time.monotonic() < retry_at:
                return False
            self.text()
            for row in range(self.dimensions[0]):
                line = ''.join(self.cells.get((row, col), ' ') for col in range(self.dimensions[1]))
                if 'Open Workspace' in line and 'Sessions' in line:
                    if tab == 'Git' and 'Git' not in line:
                        return False
                    col = line.index(tab) + 1
                    self.send(f'\x1b[<0;{col};{row + 1}M\x1b[<0;{col};{row + 1}m'.encode())
                    retry_at = time.monotonic() + .3
                    break
            return False
        self.wait(select)

    def mode_focused(self, pane):
        pane = next((new + pane[len(old):] for old, new in MODE_ALIASES.items()
                     if pane == old or pane.startswith(old + ' ·')), pane)
        return '┏' + pane in self.text()

    def expect_focus(self, pane):
        # Later cursor positioning can follow the frame that drew the focused border.
        self.wait(lambda: self.mode_focused(pane))

    def expect_action(self, label, present=True):
        self.send(b'?')
        self.expect('Search:')
        self.send(label.encode())
        self.expect(label if present else 'No matching actions')
        if present:
            self.wait(lambda: self.text().count(label) >= 2)
        self.send(b'?')
        self.wait(lambda: 'Actions & shortcuts' not in self.text())
    def action(self, label):
        self.send(b'?')
        self.expect('Search:')
        self.send(label.encode())
        self.wait(lambda: self.text().count(label) >= 2)
        self.send(b'\r')

    def create_session(self):
        self.send(b'n')
        self.expect('╭ New session ')
        self.send(b'\r')

    def inspect(self, expected):
        self.expect('╭ Workspace')
        self.wait(lambda: all(marker not in self.text() for marker in ('Loading', 'refreshing', 'Fetching metadata')) and '? Actions' in self.text())
        self.send(b'i')
        self.expect('Session information')
        if expected.startswith('ID: '):
            self.send(b'\x1b[F')
            expected='Session ID '+expected[4:]
        elif expected == 'DIRECTORY MISMATCH':
            expected="Folder differs from Codex's current resume destination."
        self.expect(expected)
        self.send(b'i')
        self.wait(lambda: 'Session information' not in self.text())
    def finish(self):
        self.send(b'\x03')
        self.wait(lambda: self.child.poll() is not None)
        assert self.child.returncode == 0, self.text()[-2000:]
        assert termios.tcgetattr(self.slave) == self.original
    def close(self):
        if self.child.poll() is None:
            self.child.terminate()
            try:
                self.child.wait(timeout=8)
            except subprocess.TimeoutExpired:
                self.child.kill()
        self.child.wait()
        os.close(self.master)
        os.close(self.slave)
        self.state.cleanup()
