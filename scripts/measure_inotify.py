#!/usr/bin/env python3
"""Compare Linux inotify entries, Git probes, PTY output and CPU in two Tracr windows."""
import argparse
import ctypes
from collections import Counter
from contextlib import ExitStack
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tests/fixtures/app-server'))
from pty_support import Terminal


def file_handle(path):
    # Btrfs exposes different device numbers in stat and inotify fdinfo.
    # Both name_to_handle_at and fdinfo use the filesystem's export handle.
    buffer = ctypes.create_string_buffer(136)
    struct.pack_into('I', buffer, 0, 128)
    mount = ctypes.c_int()
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.name_to_handle_at(-100, os.fsencode(path), buffer, ctypes.byref(mount), 0) != 0:
        return None
    size, kind = struct.unpack_from('Ii', buffer)
    return kind, buffer.raw[8:8 + size].hex()


def entries(pid, index, handles):
    counts = Counter()
    for fd in Path(f'/proc/{pid}/fdinfo').iterdir():
        try:
            info = fd.read_text()
        except FileNotFoundError:
            continue
        for line in info.splitlines():
            if not line.startswith('inotify wd:'):
                continue
            fields = dict(token.split(':', 1) for token in line.split()[1:])
            key = int(fields['sdev'], 16), int(fields['ino'], 16)
            category = index.get(key)
            if category is None and 'f_handle' in fields:
                category = handles.get((int(fields['fhandle-type'], 16), fields['f_handle']))
            counts[category or 'outside_fixture'] += 1
    return {'pid': pid, 'entries': sum(counts.values()), 'by_path': dict(sorted(counts.items()))}


def sample(term, calls, seconds, action=None):
    def cpu():
        ticks = Path(f'/proc/{term.child.pid}/stat').read_text().split(') ')[1].split()
        return sum(map(int, ticks[11:13])), sum(map(int, ticks[13:15]))

    first_cpu = cpu()
    first_bytes = len(term.output)
    mark = calls.stat().st_size
    start = time.monotonic()
    if action:
        action()
    term.wait(lambda: time.monotonic() - start >= seconds, timeout=seconds + 10)
    elapsed = time.monotonic() - start
    with calls.open('rb') as stream:
        stream.seek(mark)
        commands = stream.read().splitlines()
    cpu_percent = [round((end - begin) * 100 / os.sysconf('SC_CLK_TCK') / elapsed, 2)
                   for begin, end in zip(first_cpu, cpu())]
    return {'seconds': round(elapsed, 2), 'parent_cpu_percent': cpu_percent[0],
            'child_cpu_percent': cpu_percent[1], 'git_commands': len(commands),
            'status_probes': sum(b' status ' in b' ' + line + b' ' for line in commands),
            'pty_bytes': len(term.output) - first_bytes}


def run(binary, root, count, seconds):
    repo, other = root / 'project', root / 'other'
    linked = repo / '.worktrees' / 'linked'
    env = {k: v for k, v in os.environ.items() if not k.startswith(('GIT_', 'TRACR_'))}
    env.update(HOME=str(root), GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL='/dev/null',
               GIT_CEILING_DIRECTORIES=str(root), XDG_CONFIG_HOME=str(root / 'config'),
               XDG_DATA_HOME=str(root / 'data'), XDG_CACHE_HOME=str(root / 'cache'))
    real_git = shutil.which('git')

    def git(folder, *args):
        subprocess.run([real_git, '-C', folder, *args], env=env, check=True, capture_output=True)

    for folder in (repo, other):
        folder.mkdir()
        git(folder, 'init', '-qb', 'main')
        (folder / '.gitignore').write_text('build/\n.worktrees/\n')
        (folder / 'src').mkdir()
        (folder / 'src/tracked').write_text('initial\n')
        git(folder, 'add', '.')
        git(folder, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
            'commit', '-qm', folder.name + ' initial')
    git(repo, 'worktree', 'add', '-qb', 'linked', linked)
    for folder in (repo, linked):
        (folder / 'build').mkdir()
    catalog = root / 'catalog.json'
    catalog.write_text(json.dumps({'sessions': [
        {'key': {'provider': 'codex', 'source_id': 'fixture', 'native_id': folder.name},
         'cwd': str(folder), 'title': folder.name, 'created_at': 1, 'updated_at': 1,
         'archived': False} for folder in (repo, other)]}))
    bindir = root / 'bin'
    bindir.mkdir()
    wrapper = bindir / 'git'
    # Folder discovery probes every ancestor. Treat paths above the disposable
    # project as non-repositories even when TMPDIR is in a real checkout.
    wrapper.write_text('#!/bin/sh\n'
                       'if [ "$1" = "--no-pager" ] && [ "$2" = "-C" ]; then\n'
                       '  case "$3" in "$MEASURE_ROOT"/*) ;; *) exit 128 ;; esac\n'
                       'fi\nprintf "%s\\n" "$*" >> "$MEASURE_CALLS"\nexec "$MEASURE_GIT" "$@"\n')
    wrapper.chmod(0o755)
    env.update(PATH=str(bindir) + os.pathsep + env['PATH'], MEASURE_GIT=real_git, MEASURE_ROOT=str(root))
    report = {'directories_added_per_build': count, 'binary': str(binary),
              'max_user_watches': int(Path('/proc/sys/fs/inotify/max_user_watches').read_text()),
              'snapshots': {}}
    windows = []

    def snapshot(stage):
        index = {}
        handles = {}
        categories = [(repo / '.git/objects', 'objects'), (repo / '.git', 'metadata'),
                      (linked / 'build', 'linked_build'), (linked, 'linked'),
                      (repo / 'build', 'main_build'), (repo, 'main'), (other, 'other')]
        for folder in (repo, other):
            for path in [folder, *folder.rglob('*')]:
                stat = path.stat()
                device = (os.major(stat.st_dev) << 20) | os.minor(stat.st_dev)
                category = next(name for base, name in categories if path.is_relative_to(base))
                index[device, stat.st_ino] = category
                handle = file_handle(path)
                if handle is not None:
                    handles[handle] = category
        report['snapshots'][stage] = [entries(term.child.pid, index, handles) if term.child.poll() is None
                                      else {'pid': term.child.pid, 'exited': True, 'entries': 0}
                                      for term in windows]

    with ExitStack() as stack:
        def open_window():
            calls = root / f'calls-{len(windows)}'
            calls.touch()
            term = Terminal([str(binary), 'browse', '--fixture', str(catalog), str(repo)],
                            {**env, 'MEASURE_CALLS': str(calls)})
            stack.callback(term.close)
            windows.append(term)
            term.workspace_tab('Git')
            term.expect('project initial')
            return term, calls

        def settle():
            for term in windows:
                if term.child.poll() is None:
                    end = time.monotonic() + 1.5
                    term.wait(lambda: time.monotonic() >= end)

        first, calls = open_window()
        settle()
        snapshot('one_empty_build')
        for folder in (repo, linked):
            for i in range(count):
                (folder / 'build' / str(i)).mkdir()
        settle()
        snapshot('one_full_build')
        report['idle'] = sample(first, calls, seconds)

        def churn():
            for folder in (repo, linked):
                for i in range(count):
                    (folder / 'build' / str(i) / 'artifact').touch()
        report['ignored_churn'] = sample(first, calls, seconds, churn)
        second, _ = open_window()
        settle()
        snapshot('two')
        first.workspace_tab('Folders')
        first.send(b'other')
        first.expect('> other')
        first.send(b'\r')
        first.expect('other initial')
        first.workspace_tab('Git')
        first.expect('other initial')
        settle()
        snapshot('switched_first')
        second.finish()
        snapshot('closed_second')
        mark = calls.stat().st_size
        (linked / 'src/tracked').write_text('edited while viewing other project\n')
        settle()
        with calls.open('rb') as stream:
            stream.seek(mark)
            report['inactive_linked_status_probes'] = sum(
                os.fsencode(linked) + b' status ' in line for line in stream)
        # Remove the disposable checkout with its deliberate edit and build artifacts.
        git(repo, 'worktree', 'remove', '--force', linked)
        settle()
        snapshot('removed_linked')
        first.finish()
        snapshot('closed_first')
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('--output', required=True, type=Path)
    parser.add_argument('--directories', type=int, default=256)
    parser.add_argument('--seconds', type=float, default=3)
    args = parser.parse_args()
    if args.directories < 1 or args.seconds < 1:
        parser.error('directories and seconds must be at least one')
    with tempfile.TemporaryDirectory(prefix='iw-') as directory:
        report = run(args.binary.resolve(), Path(directory).resolve(), args.directories, args.seconds)
    args.output.write_text(json.dumps(report, indent=2) + '\n')


if __name__ == '__main__':
    main()
