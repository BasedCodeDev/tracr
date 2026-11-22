"""Run a managed checkout preview through the interactive terminal."""
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile

from pty_support import Terminal

F5 = b'\x1b[15~'
F5_REPEAT = b'\x1b[15;1:2~'
F5_RELEASE = b'\x1b[15;1:3~'


def git(cwd, *args):
    subprocess.run(['git', '-C', str(cwd), *args], check=True, capture_output=True)


def running(pid):
    try:
        return Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()[0] != 'Z'
    except FileNotFoundError:
        return False


binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-checkout-preview-') as directory:
    home = Path(directory)
    main = home / 'main'
    main.mkdir()
    git(main, 'init', '-q')
    (main / 'nested').mkdir()
    (main / 'nested' / 'file').touch()
    (main / '.tracr-preview.toml').write_text('command = ["python3", "./preview.py", "live"]\n')
    (main / 'preview.py').write_text("""
import json, os, signal, sys, time
from pathlib import Path
mode = sys.argv[1]
signal.signal(signal.SIGTERM, signal.SIG_IGN)
worker = os.fork()
if worker == 0:
    while True:
        time.sleep(1)
record = Path('preview.tmp')
record.write_text(json.dumps(dict(cwd=os.getcwd(), leader=os.getpid(), worker=worker, mode=mode)))
record.replace('preview.json')
with Path('launches').open('a') as launches:
    launches.write(mode + '\\n')
if mode == 'fail':
    print('fixture stdout', flush=True)
    print('fixture stderr', file=sys.stderr, flush=True)
    sys.exit(9)
while True:
    time.sleep(1)
""")
    git(main, 'add', '.')
    git(main, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.test', 'commit', '-qm', 'Preview fixture')
    checkout = home / 'checkout'
    git(main, 'worktree', 'add', '-qb', 'feature', str(checkout))
    nested = checkout / 'nested'
    fake = home / 'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)

    def settings(status='idle'):
        path = home / 'fake.next.json'
        path.write_text(json.dumps(dict(
            db_cwd=str(nested), read_cwd=str(nested), scroll_fixture=True,
            live_threads=dict(first=dict(type=status, activeFlags=[])),
        )))
        path.replace(home / 'fake.json')

    settings()
    config = home / 'config.toml'
    config.write_text('')
    args = [binary, '--config', str(config), '--codex-home', str(home), '--codex-bin', str(fake), str(nested)]
    record = checkout / 'preview.json'
    command_path = checkout / '.tracr-preview.toml'

    def open_terminal():
        terminal = Terminal(args)
        terminal.inspect('ID: first')
        terminal.send(b'\r')
        terminal.expect('F5 Preview')
        return terminal

    def preview_moment(terminal, mode):
        terminal.wait(lambda: record.exists() and json.loads(record.read_text())['mode'] == mode)
        result = json.loads(record.read_text())
        assert result['cwd'] == str(checkout)
        return result

    def stopped(terminal, data):
        terminal.wait(lambda: all(not running(data[process]) for process in ('leader', 'worker')))

    def approve(terminal):
        terminal.send(b'\t')
        terminal.expect('>[ Launch ]')
        terminal.send(b'\r')

    terminal = open_terminal()
    try:
        terminal.send(F5)
        terminal.expect('Launch checkout preview?')
        terminal.send(b'\r')
        terminal.wait(lambda: 'Launch checkout preview?' not in terminal.text())
        assert not record.exists()
        terminal.send(F5)
        terminal.expect('Launch checkout preview?')
        approve(terminal)
        first = preview_moment(terminal, 'live')

        terminal.send(F5_REPEAT + F5_RELEASE + b'\x1b[O\x1b[I')
        terminal.expect('F5 Stop preview')
        terminal.send(b'\x1b`')
        terminal.expect_focus('Folders · ')
        assert running(first['leader'])
        terminal.send(b'\x1b`')
        terminal.expect('F5 Stop preview')
        assert (checkout / 'launches').read_text().splitlines() == ['live']
        assert not (home / 'terminal-input.bin').exists() or b'15~' not in (home / 'terminal-input.bin').read_bytes()

        terminal.send(F5)
        stopped(terminal, first)
        terminal.expect('F5 Preview')
        command_path.write_text('command = ["python3", "./preview.py", "fail"]\n')
        terminal.send(F5)
        terminal.expect('Launch checkout preview?')
        terminal.expect('"fail"')
        approve(terminal)
        failed = preview_moment(terminal, 'fail')
        stopped(terminal, failed)
        terminal.expect('fixture stdout')
        terminal.expect('fixture stderr')
        terminal.send(b'\x1b')
        terminal.expect('F5 Preview')

        command_path.write_text((main / '.tracr-preview.toml').read_text())
        record.unlink()
        terminal.send(F5)
        revised = preview_moment(terminal, 'live')
        settings('active')
        stopped(terminal, revised)
        terminal.expect('F5 Preview')

        settings()
        record.unlink()
        terminal.send(F5)
        backgrounded = preview_moment(terminal, 'live')
        terminal.send(b'\x02')
        stopped(terminal, backgrounded)
    finally:
        terminal.close()

    config.write_text(f'[preview_overrides.{json.dumps(str(checkout))}]\ncommand = ["python3", "./preview.py", "override"]\n')
    command_path.write_text('invalid shared TOML')
    terminal = open_terminal()
    try:
        terminal.send(F5)
        terminal.expect('Approve this override for this checkout')
        approve(terminal)
        overridden = preview_moment(terminal, 'override')
        git(main, 'worktree', 'remove', '--force', str(checkout))
        stopped(terminal, overridden)
        terminal.expect('F5 Preview')
    finally:
        terminal.close()

    git(main, 'worktree', 'add', '-q', str(checkout), 'feature')
    terminal = open_terminal()
    try:
        terminal.send(F5)
        terminal.expect('Launch checkout preview?')
        approve(terminal)
        last = preview_moment(terminal, 'override')
        terminal.child.send_signal(signal.SIGTERM)
        terminal.child.wait(timeout=8)
        assert terminal.child.returncode == 0
        assert all(not running(last[process]) for process in ('leader', 'worker'))
    finally:
        terminal.close()
