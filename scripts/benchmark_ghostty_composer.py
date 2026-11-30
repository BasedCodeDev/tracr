#!/usr/bin/env python3
"""Compare visible composer edits in disposable Ghostty windows on Hyprland."""
import argparse
import json
import os
from pathlib import Path
import re
import signal
import socket
import struct
import subprocess
import tempfile
import time
import uuid

from benchmark_input import ROOT, embedded_runtime, isolated_codex, process_terminal_size, summarize
from real_check import stop_daemons


def window():
    return json.loads(subprocess.check_output(['hyprctl', 'activewindow', '-j']))

class_name = f'io.tracr.composer.fixture{uuid.uuid4().hex[:12]}'

def focused():
    return window().get('class') == class_name


def focus_fixture():
    clients = json.loads(subprocess.check_output(['hyprctl', 'clients', '-j']))
    target = next((client for client in clients if client['class'] == class_name), None)
    if target:
        subprocess.run(['hyprctl', 'dispatch', 'focuswindow', f"address:{target['address']}"],
                       check=True, stdout=subprocess.DEVNULL)

def type_keys(*keys):
    if not focused():
        raise RuntimeError('Fixture window lost focus')
    subprocess.run(['wtype', *keys], check=True)

def capture(geometry):
    output = subprocess.check_output(['grim', '-s', '1', '-t', 'ppm', '-g', geometry, '-'])
    header = re.match(rb'P6\s+(\d+)\s+(\d+)\s+255\n', output)
    if not header:
        raise RuntimeError('Invalid screenshot sample')
    return (*map(int, header.groups()), output[header.end():])

def geometry(box):
    return f'{box[0]},{box[1]} {box[2]}x{box[3]}'

def host_stop(runtime):
    directory = runtime / 'tracr'
    if not directory.is_dir():
        return
    fd = os.open(directory, os.O_DIRECTORY)
    try:
        with socket.socket(socket.AF_UNIX) as peer:
            try:
                peer.connect(f'/proc/self/fd/{fd}/terminals.sock')
            except (FileNotFoundError, ConnectionRefusedError):
                return
            pid, uid, _ = struct.unpack('3i', peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        if uid != os.getuid():
            raise RuntimeError('Wrong fixture terminal host')
        os.kill(pid, signal.SIGTERM)
    finally:
        os.close(fd)

def compare_one(base, mode, tracr, codex, count, size=None):
    project, env = isolated_codex(base / mode)
    runtime = base / mode / 'runtime'
    runtime.mkdir(mode=0o700)
    env['XDG_RUNTIME_DIR'] = str(runtime)
    env['TERM'] = 'xterm-256color'
    if mode == 'direct':
        cmd = [codex, '--cd', str(project)]
    else:
        cmd = [tracr, '--codex-home', env['CODEX_HOME'], '--codex-bin', codex, str(project)]
    pid_path = base / mode / 'pid'
    # Keep the outer windows identical and match the direct composer to the
    # embedded PTY, whose last outer row belongs to the Tracr footer.
    wrapper = base / mode / 'launch'
    wrapper.write_text(
        'pid_path=$1\nshift\n'
        'if [ "$1" != "-" ]; then sleep .5; stty rows "$1" cols "$2" || exit; fi\n'
        'shift 2\nprintf "%s\\n" "$$" > "$pid_path"\nexec "$@"\n'
    )
    dimensions = tuple(map(str, size)) if size else ('-', '-')
    full = ['ghostty', '--gtk-single-instance=false', f'--class={class_name}', '--title=Composer latency fixture',
            '--config-default-files=false', '--cursor-style-blink=false', '--window-width=120', '--window-height=30',
            '-e', '/usr/bin/env', '-i', *(f'{key}={value}' for key, value in env.items()),
            '/bin/sh', str(wrapper), str(pid_path), *dimensions, *cmd]
    log_path = base / f'ghostty-{mode}.log'
    log = log_path.open('wb')
    gui = subprocess.Popen(full, stdout=log, stderr=log)
    try:
        deadline = time.monotonic() + 5
        while not focused():
            if time.monotonic() > deadline or gui.poll() is not None:
                detail = log_path.read_text(errors='replace')[-1500:]
                raise RuntimeError(f'Fixture window did not become focused ({gui.poll()}): {detail}')
            focus_fixture()
            time.sleep(.05)
        time.sleep(1)
        if mode == 'embedded':
            type_keys('-k', 'Right')
            time.sleep(.35)
            type_keys('-k', 'Return')
            time.sleep(1.35)
        pid = int(pid_path.read_text())
        if mode == 'embedded':
            measurement = embedded_runtime(pid, runtime, tracr, codex)
        else:
            measurement = {'composer_size': process_terminal_size(pid)}
            if not os.path.samefile(codex, f'/proc/{pid}/exe'):
                raise RuntimeError('The standalone composer has a different executable')
            if measurement['composer_size'] != size:
                raise RuntimeError(f"The standalone PTY is {measurement['composer_size']}, expected {size}")
        type_keys('latencyfixture')
        time.sleep(.55)
        state = window()
        if state.get('class') != class_name:
            raise RuntimeError('Fixture window lost focus')
        x, y = state['at']
        width, height = state['size']
        whole = geometry((x, y, width, height))
        w, h, a = capture(whole)
        type_keys('x')
        time.sleep(.35)
        _, _, b = capture(whole)
        type_keys('-k', 'BackSpace')
        time.sleep(.35)
        _, _, stable = capture(whole)
        # Keep only differences that disappeared when the test glyph was erased.
        changes = []
        for pos in range(0, len(a), 3):
            px, py = (pos // 3) % w, (pos // 3) // w
            if 12 < px < w // 2 and 60 < py < h - 20 and a[pos:pos+3] == stable[pos:pos+3] and a[pos:pos+3] != b[pos:pos+3]:
                changes.append((px, py))
        if not changes:
            raise RuntimeError(f'No composer glyph change was visible in {mode}')
        left, top = min(c[0] for c in changes), min(c[1] for c in changes)
        right, bottom = max(c[0] for c in changes)+1, max(c[1] for c in changes)+1
        if right-left > 50 or bottom-top > 40:
            raise RuntimeError(f'Unexpected glyph bounds in {mode}: {left},{top} {right-left}x{bottom-top}')
        crop = geometry((x+left, y+top, right-left, bottom-top))
        def tile(rgb):
            return b''.join(rgb[3*(py*w+left):3*(py*w+right)] for py in range(top,bottom))
        targets = [tile(b), tile(stable)]
        samples, capture_cost = [], []
        for i in range(count):
            if not focused():
                raise RuntimeError('Fixture window lost focus')
            started = time.monotonic_ns()
            subprocess.run(['wtype', 'x'] if i%2 == 0 else ['wtype', '-k', 'BackSpace'], check=True)
            target = targets[i%2]
            while True:
                tick = time.monotonic_ns()
                _, _, frame = capture(crop)
                arrived = time.monotonic_ns()
                capture_cost.append((arrived-tick)/1e6)
                if frame == target:
                    samples.append((arrived-started)/1e6)
                    break
                if arrived-started > 800_000_000:
                    raise RuntimeError(f'Timed out sampling {mode} glyph')
        return {**measurement, 'window_geometry': [width,height], 'glyph_crop': [right-left,bottom-top],
                'capture_ms':summarize(capture_cost), 'latency_ms':summarize(samples), 'samples':samples}
    finally:
        gui.terminate()
        try:
            gui.wait(timeout=5)
        except subprocess.TimeoutExpired:
            gui.kill()
            gui.wait()
        host_stop(runtime)
        stop_daemons(codex, env, base / mode)
        log.close()

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tracr', type=lambda path: str(Path(path).resolve(strict=True)))
    parser.add_argument('codex', type=lambda path: str(Path(path).resolve(strict=True)))
    parser.add_argument('--samples', type=int, default=30)
    args = parser.parse_args()
    if args.samples < 1:
        parser.error('--samples must be positive')
    scratch = ROOT / '.tmp'
    scratch.mkdir(exist_ok=True)
    if scratch.resolve() != scratch:
        parser.error('the worktree .tmp directory must not be a symlink')
    monitor = next(m for m in json.loads(subprocess.check_output(['hyprctl', 'monitors', '-j']))
                   if m['focused'])
    results = {'refresh_hz': monitor['refreshRate']}
    with tempfile.TemporaryDirectory(prefix='composer-ghostty-', dir=scratch) as directory:
        base = Path(directory)
        results['embedded'] = compare_one(base, 'embedded', args.tracr, args.codex, args.samples)
        results['direct'] = compare_one(base, 'direct', args.tracr, args.codex, args.samples,
                                        results['embedded']['composer_size'])
    if results['direct']['window_geometry'] != results['embedded']['window_geometry']:
        raise RuntimeError('Fixture windows were drawn at different sizes')
    print(json.dumps(results, indent=2))


if __name__ == '__main__':
    main()
