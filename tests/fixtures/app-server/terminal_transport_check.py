"""Exercise host negotiation against isolated sockets and live disposable PTYs."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import select
import socket
import struct
import subprocess
import tempfile
import threading
import time

from pty_support import Terminal, terminal_runtime


PROTOCOL = 7
UPGRADE_MESSAGE = 'Tracr host version mismatch. Finish sessions, close old windows, then retry.'
NOTIFICATION_ERROR = 'Terminal notifications are unavailable. Try opening the session again.'


def wait_for(predicate, timeout=8):
    deadline = time.monotonic() + timeout
    while not predicate():
        assert time.monotonic() < deadline, 'host did not reach the expected state'
        time.sleep(.025)


def frame(peer):
    header = peer.recv(4, socket.MSG_WAITALL)
    if not header:
        return b''
    if len(header) != 4:
        raise EOFError('incomplete frame header')
    (size,) = struct.unpack('!I', header)
    assert size <= 1024, 'unexpected initial protocol frame'
    payload = peer.recv(size, socket.MSG_WAITALL)
    if len(payload) != size:
        raise EOFError('incomplete frame payload')
    return header + payload


class NotificationProxy:
    """Pass through the real host protocol and control notification connections."""

    def __init__(self, listener, destination):
        self.listener = listener
        self.destination = destination
        self.reject = threading.Event()
        self.channels = []
        self.channels_lock = threading.Lock()
        self.stopped = threading.Event()
        self.thread = threading.Thread(target=self.accept, daemon=True)
        self.listener.settimeout(.1)
        self.thread.start()

    def accept(self):
        while not self.stopped.is_set():
            try:
                peer, _ = self.listener.accept()
            except TimeoutError:
                continue
            threading.Thread(target=self.relay, args=(peer,), daemon=True).start()

    def relay(self, peer):
        with peer, socket.socket(socket.AF_UNIX) as upstream:
            try:
                upstream.connect(self.destination)
                hello = frame(peer)
                if not hello:
                    return
                upstream.sendall(hello)
                peer.sendall(frame(upstream))
                request = frame(peer)
                if not request:
                    return
                if request[4:] == b'"NotificationChannel"':
                    if self.reject.is_set():
                        self.reject.clear()
                        return
                    with self.channels_lock:
                        self.channels.append(peer)
                upstream.sendall(request)
                while True:
                    ready, _, _ = select.select([peer, upstream], [], [])
                    for source in ready:
                        data = source.recv(65536)
                        if not data:
                            return
                        (upstream if source is peer else peer).sendall(data)
            except (OSError, EOFError):
                # A window or the test's host may close its side first.
                pass

    def close(self):
        self.stopped.set()
        self.thread.join()

    def drop_first_subscription(self):
        with self.channels_lock:
            self.channels[0].shutdown(socket.SHUT_RDWR)


@contextmanager
def proxy_host(binary, runtime):
    front = Path(terminal_runtime()) / 'tracr'
    front.mkdir(mode=0o700, exist_ok=True)
    upstream = runtime / 'tracr'
    process = subprocess.Popen([binary, '--terminal-host-internal'],
                               env={**os.environ, 'XDG_RUNTIME_DIR': str(runtime)})
    try:
        wait_for((upstream / 'terminals.sock').exists)
        upstream_dir = os.open(upstream, os.O_DIRECTORY)
        front_dir = os.open(front, os.O_DIRECTORY)
        try:
            with socket.socket(socket.AF_UNIX) as listener:
                listener.bind(f'/proc/self/fd/{front_dir}/terminals.sock')
                listener.listen()
                proxy = NotificationProxy(listener, f'/proc/self/fd/{upstream_dir}/terminals.sock')
                try:
                    yield proxy
                finally:
                    proxy.close()
                    (front / 'terminals.sock').unlink()
        finally:
            os.close(front_dir)
            os.close(upstream_dir)
    finally:
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=8)


class Fixture:
    def __init__(self, root):
        self.root = root
        self.project = root / 'listed'
        self.project.mkdir()
        self.config = root / 'config.toml'
        self.config.touch()
        self.fake = Path(__file__).with_name('fake.py').resolve()
        self.windows = []
        (root / 'fake.json').write_text(json.dumps({
            'read_cwd': str(self.project), 'scroll_fixture': True, 'shared_update': True,
            'report_new_session_id': True,
        }))

    def open(self, binary):
        trace = self.root / f'trace-{len(self.windows)}'
        trace.mkdir()
        env = {key: value for key, value in os.environ.items() if key != 'TRACR_DEV_CONTROL'}
        command = [binary, '--config', str(self.config), '--codex-home', str(self.root),
                   '--codex-bin', str(self.fake), str(self.project)]
        terminal = Terminal(command, {**env, 'TRACR_STARTUP_TRACE_DIR': str(trace),
                                      'GIT_CEILING_DIRECTORIES': str(self.root)},
                            start_tab='Projects')
        terminal.trace = trace
        self.windows.append(terminal)
        return terminal

    def trace_events(self, terminal, stage, event):
        return [record for path in terminal.trace.glob('tracr-startup-*.jsonl')
                for line in path.read_bytes().splitlines(keepends=True) if line.endswith(b'\n')
                if (record := json.loads(line))['stage'] == stage and record['event'] == event]

    def expect_trace(self, terminal, stage, event='mark', count=PROTOCOL):
        terminal.wait(lambda: self.trace_events(terminal, stage, event))
        assert [record.get('count') for record in self.trace_events(terminal, stage, event)] == [count]

    def focus_sessions(self, terminal):
        terminal.wait(terminal.workspace_visible)
        terminal.send(b'\x1b[C')
        terminal.expect_focus('Search')
        terminal.expect('Task first')

    def start_composer(self, terminal):
        self.focus_sessions(terminal)
        terminal.create_session()
        terminal.expect('COMPOSER')
        return json.loads((self.root / 'launch.json').read_text())['pid']

    def attach(self, terminal):
        terminal.expect('Untitled · listed')
        terminal.send(b'\x1b~')
        terminal.expect('Activity panel (1)')
        terminal.send(b'\r')
        terminal.expect('COMPOSER')

    def close(self):
        for terminal in reversed(self.windows):
            terminal.close()
        self.windows.clear()


def legacy_replacement(binary, legacy, fixture):
    old = fixture.open(legacy)
    old_pid = fixture.start_composer(old)
    rejected = fixture.open(binary)
    rejected.expect(UPGRADE_MESSAGE)
    fixture.expect_trace(rejected, 'terminal_host_incompatible')
    fixture.focus_sessions(rejected)
    rejected.send(b'\r')
    fixture.expect_trace(rejected, 'terminal_host_incompatible', 'host')
    rejected.expect(UPGRADE_MESSAGE)
    assert 'Terminal host disconnected' not in rejected.text()
    assert len(list(fixture.root.glob('launch-*.json'))) == 1

    old.send(b'b')
    old.expect('SHARED-UPDATE-1')
    old.send(b'x')
    old.wait(lambda: 'COMPOSER' not in old.text())
    old.finish()
    wait_for(lambda: not (Path(terminal_runtime()) / 'tracr' / 'terminals.sock').exists())

    # Retry the same saved session in the same window after the old host exits.
    rejected.send(b'\r')
    fixture.expect_trace(rejected, 'terminal_host_notifications', 'host')
    rejected.expect('COMPOSER')
    assert json.loads((fixture.root / 'launch.json').read_text())['pid'] != old_pid
    rejected.send(b'x')
    rejected.wait(lambda: 'COMPOSER' not in rejected.text())
    rejected.finish()
    wait_for(lambda: not (Path(terminal_runtime()) / 'tracr' / 'terminals.sock').exists())


def current_host(binary, fixture, proxy):
    owner = fixture.open(binary)
    fixture.expect_trace(owner, 'terminal_host_notifications')
    pid = fixture.start_composer(owner)
    proxy.reject.set()
    rejected = fixture.open(binary)
    rejected.expect(NOTIFICATION_ERROR)
    fixture.expect_trace(rejected, 'terminal_host_notification_failed')
    fixture.focus_sessions(rejected)
    proxy.reject.set()
    rejected.create_session()
    fixture.expect_trace(rejected, 'terminal_host_notification_failed', 'host')
    rejected.expect(NOTIFICATION_ERROR)
    assert 'Terminal host disconnected' not in rejected.text()
    owner.send(b'b')
    owner.expect('SHARED-UPDATE-1')
    rejected.send(b'\x1b')
    rejected.wait(lambda: '╭ New session ' not in rejected.text())
    rejected.finish()

    fixture.expect_trace(owner, 'startup_settled', count=None)
    proxy.drop_first_subscription()
    owner.expect('Terminal updates degraded')
    fixture.expect_trace(owner, 'terminal_host_notifications_lost', 'host')
    # Read the live echo and the child's input log after only the side channel closes.
    owner.send(b'jkb')
    owner.expect('SHARED-UPDATE-2')
    assert (fixture.root / 'terminal-input.bin').read_bytes() == b'bjkb'

    reopened = fixture.open(binary)
    fixture.expect_trace(reopened, 'terminal_host_notifications')
    fixture.attach(reopened)
    reopened.send(b'b')
    reopened.expect('SHARED-UPDATE-3')
    owner.expect('SHARED-UPDATE-3')
    fixture.expect_trace(owner, 'terminal_host_notifications_lost', 'host')
    assert json.loads((fixture.root / 'launch.json').read_text())['pid'] == pid
    assert len(list(fixture.root.glob('launch-*.json'))) == 1
    reopened.send(b'x')
    reopened.wait(lambda: 'COMPOSER' not in reopened.text())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=lambda name: Path(name).resolve())
    parser.add_argument('--legacy', type=lambda name: Path(name).resolve())
    args = parser.parse_args()
    if args.legacy:
        with tempfile.TemporaryDirectory(prefix='tracr-legacy-') as root:
            fixture = Fixture(Path(root))
            try:
                legacy_replacement(args.binary, args.legacy, fixture)
            finally:
                fixture.close()
    with tempfile.TemporaryDirectory(prefix='tracr-notifications-') as root:
        root = Path(root)
        runtime = root / 'runtime'
        runtime.mkdir(mode=0o700)
        fixture = Fixture(root)
        with proxy_host(args.binary, runtime) as proxy:
            try:
                current_host(args.binary, fixture, proxy)
            finally:
                fixture.close()
    print('host negotiation, notification loss, and live-session sharing passed')


if __name__ == '__main__':
    main()
