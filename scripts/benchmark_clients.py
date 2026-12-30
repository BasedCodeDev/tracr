#!/usr/bin/env python3
"""Linux multi-window CPU, RSS, watch and observer regression benchmark."""
import argparse
import json
import os
from pathlib import Path
import select
import subprocess
import tempfile
import time

from benchmark_input import BenchmarkWindow, FIXTURES, ROOT, summarize, terminal_runtime


def counters(window):
    proc = Path(f'/proc/{window.child.pid}')
    stat = (proc / 'stat').read_text().rsplit(')', 1)[1].split()
    watches = []
    live_owner = False
    for fd in (proc / 'fd').iterdir():
        try:
            name = os.readlink(fd)
            if 'inotify' in name or 'shared-v1-live-' in name:
                info = (proc / 'fdinfo' / fd.name).read_text()
                if 'inotify' in name:
                    watches.append(info.count('inotify wd:'))
                elif 'lock:' in info:
                    live_owner = True
        except FileNotFoundError:
            continue  # A short-lived child pipe closed between enumeration and read.
    io = dict(line.split(': ') for line in (proc / 'io').read_text().splitlines())
    return dict(ticks=int(stat[11]) + int(stat[12]), rss=int(stat[21]) * os.sysconf('SC_PAGE_SIZE'),
                watches=sum(watches), largest=max(watches, default=0), owner=live_owner,
                read=int(io['rchar']))


def pump(windows, seconds, until=lambda: False):
    fds = {w.master: w for w in windows}
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if until():
            return True
        for fd in select.select(list(fds), [], [], .05)[0]:
            chunk = os.read(fd, 65536)
            if not chunk:
                raise RuntimeError('fixture client closed unexpectedly')
            fds[fd].output.extend(chunk)
    return until()


def run(args, root, count):
    project = root / 'listed'
    project.mkdir(parents=True)
    env = dict(os.environ)
    for key in list(env):
        if key.startswith(('GIT_', 'TRACR_', 'CODEX_')):
            env.pop(key)
    env.update(XDG_CONFIG_HOME=str(root / 'config'), XDG_CACHE_HOME=str(root / 'cache'),
               XDG_STATE_HOME=str(root / 'state'), TMPDIR=tempfile.tempdir,
               GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull,
               GIT_CEILING_DIRECTORIES=str(root))
    subprocess.run(['git', 'init', '-qb', 'main', str(project)], env=env, check=True)
    subprocess.run(['git', '-C', str(project), '-c', 'user.name=Benchmark', '-c',
                    'user.email=benchmark@example.invalid', 'commit', '--allow-empty', '-qm',
                    'Fixture'], env=env, check=True)
    for i in range(args.directories):
        (project / f'dir-{i}').mkdir()
    (root / 'fake.json').write_text(json.dumps({
        'read_cwd': str(project), 'live_threads': {'first': {'type': 'idle'}},
        'extra_threads': [dict(id=f'saved-{i}', name=f'Older {i}', updatedAt=10)
                          for i in range(args.sessions - 2)],
    }))
    # Keep the ancestor folder tree inside the disposable checkout.
    state = root / 'state' / 'tracr'
    state.mkdir(parents=True)
    (state / 'browser-state.json').write_text(json.dumps({
        'folder': str(project), 'focus_by_launch_folder': {str(project): str(project)},
    }))
    log = root / 'live_requests.jsonl'

    def polls():
        return log.read_bytes().count(b'thread/loaded/list') if log.exists() else 0

    def ready():
        stats = [counters(w) for w in windows]
        return (sum(s['owner'] for s in stats) == 1 and
                sum(s['largest'] >= args.directories for s in stats) == 1 and polls() > 0)

    windows = []
    startup = []
    try:
        command = [args.binary, '--codex-home', str(root), '--codex-bin', str(FIXTURES / 'fake.py'),
                   str(project)]
        for _ in range(count):
            launched = time.monotonic()
            window = BenchmarkWindow(command, env, (30, 120))
            windows.append(window)
            window.workspace_tab('Sessions')
            window.expect('Task first')
            startup.append((time.monotonic() - launched) * 1000)
            window.send(b'\x1b[O')  # unfocused
        if not pump(windows, 45, ready):
            raise RuntimeError(f'expected one observer and one tree watcher: {[counters(w) for w in windows]}, polls={polls()}')
        pump(windows, 3)
        start = time.monotonic()
        before = [counters(w) for w in windows]
        previous = polls()
        pump(windows, args.seconds)
        after = [counters(w) for w in windows]
        elapsed = time.monotonic() - start
        requests = polls() - previous

        def delta(key):
            return sum(b[key] - a[key] for a, b in zip(before, after))

        result = dict(clients=count, seconds=round(elapsed, 2),
                      sessions_visible_ms=summarize(startup),
                      cpu_cores=round(delta('ticks') / os.sysconf('SC_CLK_TCK') / elapsed, 3),
                      rss_mib=round(sum(s['rss'] for s in after) / 2**20, 1),
                      read_mib_s=round(delta('read') / 2**20 / elapsed, 2),
                      watch_count=sum(s['watches'] for s in after), live_polls=requests)
        if not ready() or not 0 < requests <= int(elapsed / 2) + 1:
            raise RuntimeError(f'duplicate or stalled observation: {result}')
        if count > 1:
            owner = next(w for w, s in zip(windows, after) if s['owner'])
            owner.finish()
            windows.remove(owner)
            owner.close()
            previous = polls()
            if not pump(windows, 20, lambda: polls() > previous and ready()):
                raise RuntimeError('remaining clients did not take over')
            result['takeover'] = True
        return result
    finally:
        for window in windows:
            window.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=lambda p: str(Path(p).resolve()))
    parser.add_argument('--clients', nargs='+', type=int, default=[1, 4])
    parser.add_argument('--seconds', type=float, default=6)
    parser.add_argument('--directories', type=int, default=256)
    parser.add_argument('--sessions', type=int, default=200)
    args = parser.parse_args()
    if min(args.clients) < 1 or args.seconds < 3 or args.directories < 64 or args.sessions < 2:
        parser.error('use at least one client, 3 seconds, 64 directories and 2 sessions')
    scratch = ROOT / '.tmp'
    scratch.mkdir(exist_ok=True)
    if scratch.resolve() != scratch:
        parser.error('expected a real worktree scratch directory')
    tempfile.tempdir = str(scratch)
    terminal_runtime()
    for count in args.clients:
        with tempfile.TemporaryDirectory(prefix='clients-') as name:
            print(json.dumps(run(args, Path(name), count)), flush=True)


if __name__ == '__main__':
    main()
