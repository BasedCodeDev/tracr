#!/usr/bin/env python3
"""Measure Tracr input latency on Linux in disposable terminal sessions."""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import random
import re
import select
import shutil
import socket
import struct
import statistics
import subprocess
import sys
import tempfile
import termios
import time

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / 'tests/fixtures/app-server'
sys.path.insert(0, str(FIXTURES))
from pty_support import Terminal, terminal_runtime

FRAME = re.compile(rb'\x1b\[\?25[lh]')


class BenchmarkWindow(Terminal):
    def __init__(self, command, env, size):
        self.size = size
        super().__init__(command, env, start_tab=None)

    def resize(self, rows, cols):
        # Set the requested dimensions before spawning, so timed tests need no resize.
        super().resize(*self.size)


def key_latency(window, key, marker=FRAME, confirms=None):
    while select.select([window.master], [], [], 0)[0]:
        window.output.extend(os.read(window.master, 65536))
    offset = len(window.output)
    start = time.monotonic_ns()
    window.send(key)
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        if not select.select([window.master], [], [], .1)[0]:
            continue
        data = os.read(window.master, 65536)
        arrived = time.monotonic_ns()
        window.output.extend(data)
        if (marker is None or marker.search(window.output, offset)) and (confirms is None or confirms(window.text())):
            return start, arrived
    raise RuntimeError(f'No response to {key!r}. Screen tail: {window.text()[-1200:]}')


def elapsed_ms(start, end):
    return (end - start) / 1_000_000


class DiscoveryLoad:
    def __init__(self, directory, env, mode):
        self.mode = mode
        self.started = directory / 'git-started'
        self.release = directory / 'git-release'
        self.completed = directory / 'git-first-completed'
        self.trace = directory / 'trace'
        self.trace.mkdir()
        env['TRACR_STARTUP_TRACE_DIR'] = str(self.trace)
        if mode != 'active':
            return
        real_git = shutil.which('git', path=env['PATH'])
        tools = directory / 'bin'
        tools.mkdir()
        git = tools / 'git'
        git.write_text(f"""#!/usr/bin/env python3
import os, sys, time
from pathlib import Path
args = sys.argv[1:]
if len(args) > 4 and Path(args[2]).name.startswith('child-') and '--git-common-dir' in args:
    Path({str(self.started)!r}).touch()
    release = Path({str(self.release)!r})
    deadline = time.monotonic() + 30
    while not release.exists() and time.monotonic() < deadline:
        time.sleep(.01)
    time.sleep(.25)
    Path({str(self.completed)!r}).touch()
os.execv({real_git!r}, [{real_git!r}, *args])
""")
        git.chmod(0o700)
        env['PATH'] = str(tools) + os.pathsep + env['PATH']

    def settled(self):
        return any(b'"stage":"startup_settled"' in p.read_bytes()
                   for p in self.trace.glob('*.jsonl'))

    def begin(self, window):
        if self.mode == 'active':
            window.wait(self.started.exists, timeout=30)
            self.release.touch()
            window.wait(self.completed.exists, timeout=30)
        if self.mode == 'settled':
            window.wait(self.settled, timeout=90)

    def finish(self, window):
        if self.mode == 'active':
            window.wait(self.settled, timeout=90)


def idle_activity(window):
    def writes():
        try:
            counters = Path(f'/proc/{window.child.pid}/io').read_text().splitlines()
        except OSError:
            return None
        return next((int(line.split()[1]) for line in counters if line.startswith('syscw:')), None)

    while select.select([window.master], [], [], 0)[0]:
        window.output.extend(os.read(window.master, 65536))
    before = writes()
    deadline = time.monotonic() + .5
    output = bytearray()
    while (remaining := deadline - time.monotonic()) > 0:
        if select.select([window.master], [], [], remaining)[0]:
            output.extend(os.read(window.master, 65536))
    after = writes()
    window.output.extend(output)
    return {
        'frames': len(FRAME.findall(output)),
        'write_syscalls': (after - before) if before is not None and after is not None else None,
    }


def scroll_burst(window, args, wheel, down, state):
    if wheel:
        code = 65 if down else 64
        press = f'\x1b[<{code};{args.size[1] - 10};8M'.encode()
        repeat, release = press, b''
    else:
        direction = 'B' if down else 'A'
        press = f'\x1b[1;1:1{direction}'.encode()
        repeat = f'\x1b[1;1:2{direction}'.encode()
        release = f'\x1b[1;1:3{direction}'.encode()
    initial = previous = state(window.text())
    moves = []

    def observe(until):
        nonlocal previous
        while (remaining := until - time.monotonic()) > 0:
            if not select.select([window.master], [], [], remaining)[0]:
                continue
            chunk = os.read(window.master, 65536)
            arrived = time.monotonic_ns()
            window.output.extend(chunk)
            if FRAME.search(chunk) and (current := state(window.text())) != previous:
                moves.append(arrived)
                previous = current

    start = time.monotonic_ns()
    for i in range(8):
        window.send(press if i == 0 else repeat)
        observe(time.monotonic() + .035)
    if release:
        window.send(release)
    observe(time.monotonic() + .05)
    late_start = len(moves)
    observe(time.monotonic() + .08)
    late = len(moves) - late_start
    if not moves:
        # A slow baseline may only move after processing the entire burst.
        observe(time.monotonic() + 2)
        late += len(moves)
    if not moves:
        raise RuntimeError('No visible scroll movement')
    intervals = [elapsed_ms(a, b) for a, b in zip(moves, moves[1:])]
    return elapsed_ms(start, moves[0]), intervals, (initial, previous, late)


def browser(args, directory, env):
    folder = directory / 'project'
    folder.mkdir()
    folders = [folder]
    for i in range(1, args.folders):
        child = folder / f'child-{i:04d}'
        child.mkdir()
        folders.append(child)
    fixture = directory / 'catalog.json'
    fixture.write_text(json.dumps({
        'page_size': 500,
        'sessions': [
            {
                'key': {'provider': 'codex', 'source_id': 'benchmark', 'native_id': str(i)},
                'title': f'Bench session {i:05d}',
                'cwd': str(folders[i % len(folders)]),
                'created_at': 100,
                'updated_at': 100000 - i,
                'archived': False,
                'source_kind': 'cli',
            }
            for i in range(args.count)
        ],
    }))

    def selected(index):
        return re.compile(rf'> [^│]*Bench session {index:05d}\b')

    discovery = DiscoveryLoad(directory, env, args.discovery)
    command = [args.binary, 'browse', str(folder), '--fixture', str(fixture)]
    window = BenchmarkWindow(command, env, args.size)
    try:
        window.workspace_tab('Folders')
        window.send(b'\x1b[C')
        window.expect_focus('Search')
        window.expect(f'Bench session {args.folders:05d}')
        time.sleep(1.0)
        first = selected(0)
        if not first.search(window.text()):
            key_latency(window, b'\x1b[H', confirms=first.search)
        key_latency(window, b'\x1b[B', confirms=selected(args.folders).search)
        key_latency(window, b'\x1b[A', confirms=first.search)

        discovery.begin(window)
        nav = []
        during = []
        for i in range(args.samples):
            time.sleep(.025)
            down = i % 2 == 0
            key = b'\x1b[B' if down else b'\x1b[A'
            target = selected(args.folders if down else 0)
            active = not discovery.settled()
            nav.append(elapsed_ms(*key_latency(window, key, confirms=target.search)))
            if active:
                during.append(nav[-1])
        samples = {'navigation': nav}
        if during and args.discovery == 'active':
            samples['navigation_during_discovery'] = during
        if args.scroll:
            window.send(b'\x1b[?0u')
            for wheel in (False, True):
                def state(screen):
                    pattern = r'Bench session (\d+)' if wheel else r'> [^│]*Bench session (\d+)'
                    match = re.search(pattern, screen)
                    return int(match[1]) if match else None
                name = 'wheel' if wheel else 'held_key'
                first = samples[f'{name}_first'] = []
                gaps = []
                observations = []
                for i in range(10):
                    down = i % 2 == 0
                    active = not discovery.settled()
                    latency, intervals, (initial, final, late) = scroll_burst(
                        window, args, wheel, down, state,
                    )
                    first.append(latency)
                    gaps.extend(intervals)
                    observations.append({
                        'direction': 'down' if down else 'up', 'initial': initial,
                        'final': final, 'late_changes': late, 'discovery_pending': active,
                    })
                if gaps:
                    samples[f'{name}_frame_gap'] = gaps
                vars(args)[f'{name}_observations'] = observations
        discovery.finish(window)

        if args.navigation_only:
            window.finish()
            return samples

        def escape_samples(key, count):
            samples = []
            for _ in range(count):
                key_latency(window, b'?', confirms=lambda screen: 'Actions & shortcuts' in screen)
                start, end = key_latency(
                    window, key, confirms=lambda screen: 'Actions & shortcuts' not in screen,
                )
                samples.append(elapsed_ms(start, end))
            return samples

        legacy = escape_samples(b'\x1b', 40)
        window.send(b'\x1b[?0u')  # Reply to the keyboard protocol support query.
        explicit = escape_samples(b'\x1b[27u', 20)
        window.finish()
        return {**samples, 'legacy_escape': legacy, 'explicit_escape': explicit}
    finally:
        window.close()


def make_echo_child(directory, streaming, folders):
    fake = directory / 'codex'
    original = FIXTURES / 'fake.py'
    echo_log = directory / 'echo.log'
    fake.write_text(f'''#!/usr/bin/env python3
import os
import select
import sys
import time
import tty

if sys.argv[1] not in ('resume', '--cd'):
    os.execv({str(original)!r}, [{str(original)!r}, *sys.argv[1:]])
tty.setraw(0)
os.write(1, b"\\x1b[2;1HBENCH READY")
with open({str(echo_log)!r}, 'w', buffering=1) as log:
    counter = 0
    while True:
        ready, _, _ = select.select([0], [], [], {.01 if streaming else None!r})
        if not ready:
            counter += 1
            update = b"\\x1b[3;1H\\x1b[32mstreaming output\\x1b[0m " * 60
            os.write(1, update + str(counter).encode())
            continue
        key = os.read(0, 1)
        if not key or key == b'!':
            break
        received = time.monotonic_ns()
        update = b"\\x1b[1;1H" + key.upper() * 12
        write_started = time.monotonic_ns()
        os.write(1, update)
        log.write(f"{{key.hex()}} {{received}} {{write_started}}\\n")
''')
    fake.chmod(0o700)
    (directory / 'fake.json').write_text(json.dumps({
        'read_cwd': str(directory / 'listed'), 'benchmark_folders': [str(path) for path in folders],
    }))
    (directory / 'listed').mkdir()
    return fake, echo_log


def embedded(args, directory, env):
    streaming = args.case == 'stream'
    folders = []
    if args.discovery == 'active':
        folders = [directory / f'child-{i:04d}' for i in range(160)]
        for folder in folders:
            folder.mkdir()
    fake, echo_log = make_echo_child(directory, streaming, folders)
    discovery = DiscoveryLoad(directory, env, args.discovery)
    command = [
        args.binary, '--codex-home', str(directory), '--codex-bin', str(fake),
        str(directory / 'listed'),
    ]
    window = BenchmarkWindow(command, env, args.size)
    try:
        window.workspace_tab('Folders')
        window.expect('Task first')
        window.send(b'\x1b[C')
        window.expect_focus('Search')

        def read_requested():
            requests = directory / 'requests.jsonl'
            return requests.exists() and 'thread/read' in requests.read_text()

        window.wait(read_requested)
        if args.discovery == 'settled':
            discovery.begin(window)
        window.send(b'\r')
        window.expect('BENCH READY')
        if args.discovery == 'active':
            discovery.begin(window)
        elif args.discovery == 'settled' and not streaming:
            # Let the startup drawer reminder expire before counting idle frames.
            time.sleep(2.25)
        idle = idle_activity(window) if not streaming else None
        samples = []
        rng = random.Random(42)
        for i in range(args.samples):
            time.sleep(rng.uniform(.045, .085))
            key = bytes([97 + i % 26])
            start, end = key_latency(window, key, re.compile(key.upper() * 12))
            samples.append((key, start, end))

        if args.discovery == 'active' and discovery.settled():
            raise RuntimeError('Git discovery settled before the embedded samples finished')
        window.send(b'!')
        window.expect('Search')
        window.finish()
        timings = {'end_to_end': [], 'key_to_child': [], 'echo_to_pty': []}
        records = echo_log.read_text().splitlines()
        if len(records) != len(samples):
            raise RuntimeError(f'Expected {len(samples)} child reads, got {len(records)}')
        for (key, start, end), record in zip(samples, records):
            actual, received, writing = record.split()
            received, writing = int(received), int(writing)
            if actual != key.hex() or not start <= received <= writing <= end:
                raise RuntimeError(f'Unexpected child timing for {key!r}: {record}')
            timings['end_to_end'].append(elapsed_ms(start, end))
            timings['key_to_child'].append(elapsed_ms(start, received))
            timings['echo_to_pty'].append(elapsed_ms(writing, end))
        if idle is not None:
            args.activity_in_500ms_before_typing = idle
        return timings
    finally:
        window.close()


def isolated_codex(directory):
    from real_check import probe

    directory.mkdir()
    project = directory / 'project'
    project.mkdir()
    env = probe.environment(directory)
    env.update(PATH='/usr/bin:/bin', GIT_CEILING_DIRECTORIES=str(directory))
    with (directory / 'codex/config.toml').open('a') as config:
        config.write(f'\n[projects.{json.dumps(str(project))}]\ntrust_level = "trusted"\n')
    return project, env


def process_terminal_size(pid):
    with open(f'/proc/{pid}/fd/0', 'rb', buffering=0) as tty:
        return list(struct.unpack('HHHH', fcntl.ioctl(tty, termios.TIOCGWINSZ, bytes(8)))[:2])


def embedded_runtime(window_pid, runtime, binary, codex):
    # Resolve the host through the private runtime's socket. The probe opens
    # its own connection and leaves the already-connected window alone.
    directory = Path(runtime) / 'tracr'
    fd = os.open(directory, os.O_DIRECTORY)
    try:
        with socket.socket(socket.AF_UNIX) as peer:
            peer.connect(f'/proc/self/fd/{fd}/terminals.sock')
            host, uid, _ = struct.unpack('3i', peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    finally:
        os.close(fd)
    if uid != os.getuid() or any(not os.path.samefile(binary, f'/proc/{pid}/exe')
                                 for pid in (host, window_pid)):
        raise RuntimeError('The benchmark window and its isolated host are not running the same build')
    sockets = subprocess.check_output(['ss', '-xnpH'], text=True)
    window_sockets = [line.split()[5] for line in sockets.splitlines()
                      if f'pid={window_pid},' in line]
    links = sum(1 for line in sockets.splitlines()
                if f'pid={host},' in line and line.split()[7] in window_sockets)
    if links != 2:
        raise RuntimeError(f'Expected command and notification connections, found {links}')
    children = set()
    for task in Path(f'/proc/{host}/task').iterdir():
        try:
            children.update((task / 'children').read_text().split())
        except FileNotFoundError:
            continue
    for child in children:
        try:
            if not os.path.samefile(codex, f'/proc/{child}/exe'):
                continue
            return {'host_pid': host, 'window_pid': window_pid, 'notifications': True,
                    'composer_size': process_terminal_size(child)}
        except (FileNotFoundError, OSError):
            continue
    raise RuntimeError('Could not verify the Codex child terminal dimensions')


def measure_composer(window, count):
    # A fixed prefix distinguishes the actual composer from menu, title, and
    # transcript text. Each timed edit must change the expected screen state.
    prefix = 'latencyfixture'
    for i, key in enumerate(prefix.encode()):
        expected = re.compile(r'›\s*' + prefix[:i+1] + r'(?=\s|$)')
        time.sleep(.075)
        key_latency(window, bytes([key]), marker=None, confirms=expected.search)

    edits = [
        (b'x', 'x'), (b'y', 'xy'), (b'\x1b[Dz', 'xzy'),
        (b'\x7f', 'xy'), (b'\x1b[C\x7f', 'x'), (b'\x7f', ''),
    ]
    samples = []
    for i in range(count):
        key, tail = edits[i % len(edits)]
        expected = re.compile(r'›\s*' + prefix + tail + r'(?=\s|$)')
        time.sleep(.075)
        samples.append(elapsed_ms(*key_latency(window, key, marker=None, confirms=expected.search)))
    return samples


def real_composer(args, directory):
    from real_check import startup_blocker, stop_daemons

    versions = {}
    def run(mode, size):
        home = directory / mode
        project, env = isolated_codex(home)
        if mode == 'embedded':
            command = [args.binary, '--codex-home', env['CODEX_HOME'], '--codex-bin', args.codex, str(project)]
        else:
            command = [args.codex, '--cd', str(project)]
        window = BenchmarkWindow(command, env, size)
        try:
            if mode == 'embedded':
                window.workspace_tab('Folders')
                window.expect('Create new session')
                window.send(b'\x1b[C')
                window.expect_focus('Search')
                window.send(b'\r')
            def composer_ready():
                text = window.text()
                if blocker := startup_blocker(text):
                    raise RuntimeError(blocker)
                return 'OpenAI Codex' in text and '›' in text
            window.wait(composer_ready, timeout=30)
            if mode == 'embedded':
                versions.update(embedded_runtime(window.child.pid, terminal_runtime(), args.binary, args.codex))
            samples = measure_composer(window, args.samples)
            # Verify real editing outside the timed samples. All text stays
            # in the composer and only Codex's local exit command is submitted.
            window.send(b'\x03')
            window.wait(lambda: 'latencyfixture' not in window.text())
            window.send('rapid-éλ-123'.encode())
            window.expect('› rapid-éλ-123')
            window.send(b'\x1b[D\x7f')
            window.expect('› rapid-éλ-13')
            window.send(b'\x1b[200~paste-check\x1b[201~')
            window.expect('› rapid-éλ-1paste-check3')
            window.send(b'\x03')
            window.wait(lambda: 'rapid-éλ' not in window.text())
            window.send(b'/exit')
            window.expect('› /exit')
            window.send(b'\r')
            if mode == 'embedded':
                window.expect('Create new session')
                window.finish()
            else:
                window.wait(lambda: window.child.poll() is not None)
                if window.child.returncode != 0:
                    raise RuntimeError(f'Codex exited with status {window.child.returncode}')
            return samples
        finally:
            window.close()
            stop_daemons(args.codex, env, home)

    versions['codex'] = subprocess.check_output([args.codex, '--version'], text=True).strip()
    with open(args.binary, 'rb') as executable:
        versions['matched_build_sha256'] = hashlib.file_digest(executable, 'sha256').hexdigest()
    versions['tracr'] = subprocess.check_output([args.binary, '--version'], text=True).strip()
    embedded = run('embedded', args.size)
    direct = run('direct', tuple(versions['composer_size']))
    args.runtime = versions
    return {'direct': direct, 'embedded': embedded}


def summarize(samples):
    ordered = sorted(samples)
    rank95 = (len(ordered) * 95 + 99) // 100
    rank99 = (len(ordered) * 99 + 99) // 100
    return {
        'p50': round(statistics.median(ordered), 3),
        'p95': round(ordered[rank95 - 1], 3),
        'p99': round(ordered[rank99 - 1], 3),
        'max': round(ordered[-1], 3),
    }


def terminal_size(value):
    try:
        rows, cols = map(int, value.split('x'))
        if 20 <= rows <= 65535 and 100 <= cols <= 65535:
            return rows, cols
    except ValueError:
        pass
    raise argparse.ArgumentTypeError('expected ROWSxCOLS with at least 20 rows and 100 columns')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=lambda path: str(Path(path).resolve()))
    parser.add_argument('case', choices=['browser', 'embedded', 'stream', 'codex'])
    parser.add_argument('--codex', type=lambda path: str(Path(path).resolve()), help='absolute path to the real Codex executable')
    parser.add_argument('--count', type=int, default=20, help='session count for browser case')
    parser.add_argument('--folders', type=int, default=1, help='folder count for browser case')
    parser.add_argument('--discovery', choices=['default', 'active', 'settled'], default='default')
    parser.add_argument('--scroll', action='store_true', help='include held keys and wheel bursts')
    parser.add_argument('--navigation-only', action='store_true', help='skip Escape probes in browser case')
    parser.add_argument('--size', type=terminal_size, default=(30, 120))
    parser.add_argument('--samples', type=int, default=60, help='number of navigation or echo samples')
    args = parser.parse_args()
    if args.case == 'browser' and args.discovery == 'active' and args.folders < 2:
        parser.error('active discovery requires multiple browser folders')
    if args.case == 'codex' and (not args.codex or not os.access(args.codex, os.X_OK)):
        parser.error('codex case requires --codex pointing to the installed executable')
    if args.samples < 1:
        parser.error('--samples must be positive')
    if args.case == 'browser' and (args.folders < 1 or args.count <= args.folders):
        parser.error('the browser fixture needs at least one folder and two sessions in its root')

    scratch = ROOT / '.tmp'
    scratch.mkdir(exist_ok=True)
    if scratch.resolve() != scratch:
        parser.error('the worktree .tmp directory must not be a symlink')
    tempfile.tempdir = str(scratch)
    with tempfile.TemporaryDirectory(prefix='benchmark-input-') as name:
        directory = Path(name)
        env = dict(os.environ)
        for key in ('COLORTERM', 'TRACR_DEV_CONTROL', 'TRACR_STARTUP_TRACE_DIR'):
            env.pop(key, None)
        env.update(
            TMPDIR=str(scratch),
            XDG_CONFIG_HOME=str(directory / 'config'),
            XDG_CACHE_HOME=str(directory / 'cache'),
        )
        # Keep Git commands confined to the disposable project, including when invoked from a worktree.
        git_vars = subprocess.check_output(['git', 'rev-parse', '--local-env-vars'], text=True).splitlines()
        for key in git_vars:
            env.pop(key, None)
        subprocess.run(['git', 'init', '-q', str(directory)], check=True, env=env)
        subprocess.run([
            'git', '-C', str(directory), '-c', 'core.hooksPath=/dev/null',
            '-c', 'user.name=Benchmark', '-c', 'user.email=benchmark@example.invalid',
            '-c', 'commit.gpgSign=false', 'commit', '-qm', 'Benchmark fixture', '--allow-empty',
        ], check=True, env=env)
        if args.case == 'codex':
            samples = real_composer(args, directory)
        else:
            measure = browser if args.case == 'browser' else embedded
            samples = measure(args, directory, env)
        print(json.dumps({
            'parameters': vars(args),
            'summary_ms': {name: summarize(values) for name, values in samples.items()},
            'samples_ms': samples,
        }, indent=2))


if __name__ == '__main__':
    main()
