#!/usr/bin/env python3
"""Measure Tracr input latency on Linux using disposable PTYs and synthetic sessions."""

import argparse
import json
import os
from pathlib import Path
import random
import re
import select
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / 'tests/fixtures/app-server'
sys.path.insert(0, str(FIXTURES))
from pty_support import Terminal

FRAME = re.compile(rb'\x1b\[\?25[lh]')


class BenchmarkWindow(Terminal):
    def __init__(self, command, env, size):
        self.size = size
        super().__init__(command, env, start_in_sessions=False)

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
        if marker.search(window.output, offset) and (confirms is None or confirms(window.text())):
            return start, arrived
    raise RuntimeError(f'No response to {key!r}. Screen tail: {window.text()[-1200:]}')


def elapsed_ms(start, end):
    return (end - start) / 1_000_000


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

    command = [args.binary, 'browse', str(folder), '--fixture', str(fixture)]
    window = BenchmarkWindow(command, env, args.size)
    try:
        window.expect_focus('Folders')
        window.send(b'\x1b[C')
        window.expect_focus('Sessions')
        window.expect(f'Bench session {args.folders:05d}')
        time.sleep(1.0)
        first = selected(0)
        if not first.search(window.text()):
            key_latency(window, b'\x1b[H', confirms=first.search)
        key_latency(window, b'\x1b[B', confirms=selected(args.folders).search)
        key_latency(window, b'\x1b[A', confirms=first.search)

        nav = []
        for i in range(args.samples):
            down = i % 2 == 0
            key = b'\x1b[B' if down else b'\x1b[A'
            target = selected(args.folders if down else 0)
            nav.append(elapsed_ms(*key_latency(window, key, confirms=target.search)))

        if args.navigation_only:
            window.finish()
            return {'navigation': nav}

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
        return {'navigation': nav, 'legacy_escape': legacy, 'explicit_escape': explicit}
    finally:
        window.close()


def make_echo_child(directory, streaming):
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
    (directory / 'fake.json').write_text(json.dumps({'read_cwd': str(directory / 'listed')}))
    (directory / 'listed').mkdir()
    return fake, echo_log


def embedded(args, directory, env):
    streaming = args.case == 'stream'
    fake, echo_log = make_echo_child(directory, streaming)
    command = [
        args.binary, '--codex-home', str(directory), '--codex-bin', str(fake),
        str(directory / 'listed'),
    ]
    window = BenchmarkWindow(command, env, args.size)
    try:
        window.expect('Task first')
        window.send(b'\x1b[C')
        window.expect_focus('Sessions')

        def read_requested():
            requests = directory / 'requests.jsonl'
            return requests.exists() and 'thread/read' in requests.read_text()

        window.wait(read_requested)
        window.send(b'\r')
        window.expect('BENCH READY')
        time.sleep(.2)
        samples = []
        rng = random.Random(42)
        for i in range(args.samples):
            time.sleep(rng.uniform(.045, .085))
            key = bytes([97 + i % 26])
            start, end = key_latency(window, key, re.compile(key.upper() * 12))
            samples.append((key, start, end))

        window.send(b'!')
        window.expect('Sessions')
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
        return timings
    finally:
        window.close()


def summarize(samples):
    ordered = sorted(samples)
    rank95 = (len(ordered) * 95 + 99) // 100
    return {
        'p50': round(statistics.median(ordered), 3),
        'p95': round(ordered[rank95 - 1], 3),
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
    parser.add_argument('case', choices=['browser', 'embedded', 'stream'])
    parser.add_argument('--count', type=int, default=20, help='session count for browser case')
    parser.add_argument('--folders', type=int, default=1, help='folder count for browser case')
    parser.add_argument('--navigation-only', action='store_true', help='skip Escape probes in browser case')
    parser.add_argument('--size', type=terminal_size, default=(30, 120))
    parser.add_argument('--samples', type=int, default=60, help='number of navigation or echo samples')
    args = parser.parse_args()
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
        measure = browser if args.case == 'browser' else embedded
        samples = measure(args, directory, env)
        print(json.dumps({
            'parameters': vars(args),
            'summary_ms': {name: summarize(values) for name, values in samples.items()},
            'samples_ms': samples,
        }, indent=2))


if __name__ == '__main__':
    main()
