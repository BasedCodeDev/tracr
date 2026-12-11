"""Opt-in live acceptance. No prompt submission, real homes, or launch overrides."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import termios
import time
from pty_support import Terminal

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'scripts'))
from diagnostics import run_cli, scratch_dir
spec = importlib.util.spec_from_file_location('probe', ROOT/'scripts/probe_codex_relocation.py')
probe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(probe)

class Blocked(RuntimeError):
    pass

def exit_code(results):
    if any(r['status'] == 'failed' for r in results):
        return 1
    return 2 if not results or any(r['status'] == 'blocked' for r in results) else 0

def failure(error):
    return 'blocked' if isinstance(error, Blocked) else 'failed'

def startup_blocker(text):
    lower = text.lower()
    if 'operation not permitted' in lower and ('socket' in lower or 'app-server' in lower):
        return 'Codex background-server socket is prohibited by this environment'
    for marker in ('sign in with chatgpt', 'sign in with your api key', 'do you trust', 'trust this folder'):
        if marker in lower:
            return 'Codex requires interactive authentication/trust: ' + marker
    return None

def screen_since(terminal, offset):
    screen = Terminal.__new__(Terminal)
    screen.output = terminal.output[offset:]
    return screen.text()

def history_visible(text, expected_messages):
    normalize = lambda value: ' '.join(value.replace('`', '').split())
    return bool(expected_messages) and all(normalize(message) in normalize(text) for message in expected_messages)


def ready(text, tid, cwd):
    return ('Sessions' in text and 'Projects' in text
            and 'Fetching metadata' not in text and 'Loading' not in text and 'refreshing' not in text
            and '? Actions' in text)

def verify_inventory(inventory, tid, cwd):
    assert inventory['complete'], 'inventory incomplete'
    sessions = inventory['sessions']
    assert len(sessions) == 1 and sessions[0]['key']['native_id'] == tid, 'wrong session inventory'
    assert sessions[0]['cwd'] == cwd, 'wrong inventory directory'
    assert sessions[0]['archived'] is False, 'unexpected archive state'

def verify_status(text, tid, cwd):
    session = re.search(r'(?:session(?: id)?|chat(?: id)?)\s*:\s*([\w-]+)', text, re.I)
    directory = re.search(r'(?:directory|cwd)\s*:\s*(\S+)', text, re.I)
    assert session is not None, 'Codex status lacks session identity evidence'
    assert directory is not None, 'Codex status lacks directory evidence'
    assert session[1] == tid, 'Codex resumed the wrong session'
    assert directory[1] == cwd, 'Codex resumed in the wrong directory'

def owned_daemons(home):
    """Only same-user app-server processes with the exact unique CODEX_HOME."""
    found = []
    expected = b'CODEX_HOME=' + os.fsencode(home)
    for process in Path('/proc').glob('[0-9]*'):
        try:
            if process.stat().st_uid != os.getuid():
                continue
            args = (process/'cmdline').read_bytes().split(b'\0')
            if b'app-server' in args and expected in (process/'environ').read_bytes().split(b'\0'):
                found.append(int(process.name))
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue
    return found

def submit_status(terminal):
    # Codex treats burst input as paste; acknowledge each composer edit before
    # sending Enter so the submission cannot be swallowed by paste handling.
    prefix = ''
    for character in '/status':
        prefix += character
        mark = len(terminal.output)
        terminal.send(character.encode())
        terminal.wait(lambda: len(terminal.output) > mark and '› ' + prefix in terminal.text())
    terminal.send(b'\r')

    terminal.wait(lambda: 'Session status' in terminal.text()
                  or re.search(r'(?:session|chat)(?: id)?\s*:', terminal.text(), re.I) is not None)
    pages = [terminal.text()]
    if 'Session status' in terminal.text():
        for _ in range(2):  # Overview → Configuration → Session in recent Codex.
            terminal.send(b'\x1b[C')
            settled = time.monotonic() + .2
            terminal.wait(lambda: time.monotonic() >= settled)
            pages.append(terminal.text())
    return '\n'.join(pages)


def return_to_browser(terminal):
    terminal.send(b'\x02')
    terminal.wait(terminal.workspace_visible)
    terminal.send(b'\x1b~')
    terminal.expect('Activity panel (1)')
    terminal.send(b'\r')
    terminal.wait(lambda: 'Activity panel (' not in terminal.text() and not terminal.workspace_visible())
    exit_session(terminal)


def exit_session(terminal):
    # The history fixtures run against standalone Codex. Exit from inside Codex.
    terminal.send(b'\x15/exit')
    terminal.expect('› /exit')
    settled = time.monotonic() + .5
    terminal.wait(lambda: time.monotonic() >= settled)
    terminal.send(b'\r')
    terminal.wait(terminal.workspace_visible)


def stop_selected_session(terminal):
    mark = len(terminal.output)
    terminal.action('Stop session')
    try:
        terminal.wait(lambda: 'No open sessions' in terminal.text(), timeout=40)
    except AssertionError as error:
        raise AssertionError(f'{error}\nStop output: {bytes(terminal.output[mark:])!r}') from error


def stop_owned_updater(home):
    """The daemon stop command leaves its updater behind. Signal only the
    updater whose recorded boot/start identity and isolated home still match."""
    record_path = home/'codex/app-server-daemon/daemon-updater.pid'
    if not record_path.exists():
        return None
    record = json.loads(record_path.read_text())
    pid = record['pid']
    if pid not in owned_daemons(home/'codex'):
        return None
    # pidfd pins the process, preventing a reused PID from being signalled.
    try:
        fd = os.pidfd_open(pid)
    except ProcessLookupError:
        return None
    try:
        process = Path('/proc')/str(pid)
        identity = record['processIdentity']
        fields = (process/'stat').read_text().rsplit(')', 1)[1].split()
        assert int(fields[19]) == identity['startTicks'], 'updater start identity changed'
        assert Path('/proc/sys/kernel/random/boot_id').read_text().strip() == identity['bootId'], 'updater boot identity changed'
        assert pid in owned_daemons(home/'codex'), 'updater ownership changed'
        signal.pidfd_send_signal(fd, signal.SIGTERM)
        import select
        if not select.select([fd], [], [], 5)[0]:
            signal.pidfd_send_signal(fd, signal.SIGKILL)
            assert select.select([fd], [], [], 5)[0], 'owned updater survived termination'
        return pid
    except (FileNotFoundError, ProcessLookupError):
        return None
    finally:
        os.close(fd)


def stop_daemons(codex, env, home):
    pids = owned_daemons(home/'codex')
    if not pids:
        return {'observed_pids': []}
    stop = subprocess.run([codex, 'app-server', 'daemon', 'stop'], env=env, cwd=home,
                          capture_output=True, text=True, timeout=15)
    (home/'daemon-stop.log').write_text(stop.stdout + stop.stderr)
    assert stop.returncode == 0, 'supported daemon shutdown failed'
    updater = stop_owned_updater(home)
    started = time.monotonic()
    deadline = started + 30
    while True:
        remaining = owned_daemons(home/'codex')
        (home/'daemon-cleanup.json').write_text(json.dumps({'observed_pids': pids, 'remaining_pids': remaining, 'elapsed_seconds': time.monotonic()-started}, indent=2))
        if not remaining:
            break
        assert time.monotonic() < deadline, f'test-home daemon survived 30-second shutdown wait: {remaining}'
        time.sleep(.1)
    return {'observed_pids': pids, 'updater_terminated': updater, 'shutdown_seconds': time.monotonic()-started}

def run_case(binary, codex, home, mode):
    result = {'mode': mode, 'status': 'failed', 'phases': [], 'version': None,
              'executable_sha256': None, 'session_id': None, 'expected_directory': str(home/'old')}
    terminal = None
    env = None
    phase = 'fixture'
    def passed(name, **details):
        result['phases'].append(dict(phase=name, status='passed', **details))
    try:
        fixture = probe.prepare_fixture(codex, home, mode)
        env = {**fixture['env'], 'XDG_STATE_HOME': str(home/'tracr-state')}
        # Use only system tools; never inherit caller credentials or config.
        env['PATH'] = '/usr/bin:/bin'
        tid, cwd = fixture['baseline']['id'], str(home/'old')
        # Confine discovery and trust to this disposable fixture, including when
        # scratch lives inside the developer's Git checkout.
        subprocess.run(['git', 'init', '-q', cwd], env=env, check=True)
        subprocess.run(['git', '-C', cwd, '-c', 'user.name=Fixture', '-c',
                        'user.email=fixture@example.invalid', 'commit', '--allow-empty',
                        '-qm', 'Open session fixture'], env=env, check=True)
        with (home/'codex/config.toml').open('a') as config:
            config.write('\n[projects.' + json.dumps(cwd) + ']\ntrust_level = "trusted"\n')
        result.update(session_id=tid, executable_sha256=hashlib.sha256(Path(codex).read_bytes()).hexdigest())
        result['version'] = subprocess.check_output([codex, '--version'], env=env, cwd=home, text=True, timeout=10).strip()
        passed(phase)
        phase = 'inventory'
        cmd = [binary, '--codex-home', str(home/'codex'), '--codex-bin', codex]
        listing = subprocess.run(cmd+['list','--json'], env=env, cwd=home, capture_output=True, text=True, timeout=60)
        (home/'inventory.json').write_text(listing.stdout)
        assert listing.returncode == 0, listing.stderr
        verify_inventory(json.loads(listing.stdout), tid, cwd)
        passed(phase)
        phase = 'browser-ready'
        terminal = Terminal(cmd+[cwd], env)
        terminal.wait(lambda: ready(terminal.text(), tid, cwd))
        terminal.inspect('ID: ' + tid)
        passed(phase)
        phase = 'startup'
        mark = len(terminal.output)
        terminal.send(b'\r')
        terminal.wait(lambda: not terminal.workspace_visible())
        handoff = mark
        def started():
            text = screen_since(terminal, handoff)
            raw = terminal.output[handoff:].decode(errors='replace')
            blocker = startup_blocker(raw)
            if blocker:
                raise Blocked(blocker)
            assert not terminal.workspace_visible(), 'Workspace visible while coding'
            return history_visible(text, fixture['expected_messages']) and os.tcgetpgrp(terminal.master) == terminal.child.pid
        terminal.wait(started, timeout=30)
        passed(phase, foreground_group=os.tcgetpgrp(terminal.master))
        phase = 'session-and-directory'
        mark = len(terminal.output)
        status = submit_status(terminal)
        (home/'status.txt').write_text(status)
        verify_status(status, tid, cwd)
        passed(phase)
        if 'Session status' in terminal.text():
            terminal.send(b'\x1b')
            terminal.wait(lambda: 'Session status' not in terminal.text())
        phase = 'return-to-browser'
        return_to_browser(terminal)
        terminal.workspace_tab('Sessions')
        terminal.wait(lambda: ready(terminal.text(), tid, cwd))
        terminal.inspect('ID: ' + tid)
        assert os.tcgetpgrp(terminal.master) == terminal.child.pid, 'foreground not restored'
        header = terminal.workspace_header()[1].rstrip().removesuffix('╮')
        assert header.endswith(cwd) or ('…' in header and cwd.endswith(header.rsplit('…', 1)[1])), header
        terminal.action('Refresh sessions')
        terminal.wait(lambda: ready(terminal.text(), tid, cwd))
        terminal.finish()
        passed(phase)
        result['status'] = 'passed'
    except (AssertionError, RuntimeError, OSError, ValueError, KeyError, probe.sqlite3.Error, subprocess.SubprocessError) as error:
        result['status'] = failure(error)
        result['phases'].append(dict(phase=phase, status=result['status'], reason=str(error)))
    finally:
        # Cleanup failure always dominates a blocked startup or a successful run.
        try:
            if terminal:
                terminal.close()
                assert terminal.child.returncode == 0, 'tracr did not shut down cleanly during cleanup'
                (home/'terminal.bin').write_bytes(terminal.output)
                (home/'terminal.txt').write_text(terminal.text())
            if env:
                passed('daemon-cleanup', **stop_daemons(codex, env, home))
        except (AssertionError, OSError, ValueError, subprocess.SubprocessError) as error:
            result['status'] = 'failed'
            result['phases'].append(dict(phase='cleanup', status='failed', reason=str(error)))
    return result

def run_new_case(binary, codex, home):
    home.mkdir()
    env = {**probe.environment(home), 'XDG_STATE_HOME': str(home/'tracr-state')}
    env['PATH'] = '/usr/bin:/bin'
    env['GIT_CEILING_DIRECTORIES'] = str(home)
    project = home/'project'
    project.mkdir()
    (project / '.aiproj').mkdir()
    (project / '.aiproj/project').write_text('version = 1\n')
    # Trust only this disposable empty project; no caller configuration is read.
    with (home/'codex/config.toml').open('a') as config:
        config.write('\n[projects.' + json.dumps(str(project)) + ']\ntrust_level = "trusted"\n')
    terminal = None
    result = {'mode': 'new-session', 'status': 'failed', 'phases': []}
    try:
        terminal = Terminal([binary, '--codex-home', str(home/'codex'), '--codex-bin', codex, str(project)], env)
        terminal.expect_focus('Sessions')
        mark = len(terminal.output)
        terminal.create_session()
        terminal.wait(lambda: not terminal.workspace_visible())
        handoff = mark
        def started():
            raw = terminal.output[handoff:].decode(errors='replace')
            blocker = startup_blocker(raw)
            if blocker: raise Blocked(blocker)
            return 'OpenAI Codex' in screen_since(terminal, handoff) and os.tcgetpgrp(terminal.master) == terminal.child.pid
        terminal.wait(started, timeout=30)
        mark = len(terminal.output)
        status = submit_status(terminal)
        assert re.search(r'Directory:\s*' + re.escape(str(project)), status), status
        result['phases'].append({'phase': 'new-session-directory', 'status': 'passed'})
        if 'Session status' in terminal.text():
            terminal.send(b'\x1b')
            terminal.wait(lambda: 'Session status' not in terminal.text())
        # A blank standalone session may have no saved identity yet.
        # It remains available in its folder until Codex saves it or exits.
        terminal.send(b'\x02')
        terminal.expect_focus('Sessions')
        terminal.send(b'\r')
        terminal.expect('OpenAI Codex')
        exit_session(terminal)
        terminal.send(b'\x1b~')
        terminal.expect('No open sessions')
        terminal.send(b'\x1b')
        terminal.wait(lambda: 'Activity panel (' not in terminal.text())
        terminal.finish()
        result['status'] = 'passed'
    except (AssertionError, RuntimeError, OSError, ValueError, subprocess.SubprocessError) as error:
        result['status'] = failure(error)
        result['phases'].append({'phase': 'new-session', 'status': result['status'], 'reason': str(error)})
    finally:
        try:
            if terminal:
                terminal.close()
                (home/'terminal.bin').write_bytes(terminal.output)
            result['phases'].append({'phase': 'daemon-cleanup', 'status': 'passed', **stop_daemons(codex, env, home)})
        except (AssertionError, OSError, ValueError, subprocess.SubprocessError) as error:
            result['status'] = 'failed'
            result['phases'].append({'phase': 'cleanup', 'status': 'failed', 'reason': str(error)})
    return result

def main():
    binary, codex = map(lambda p: str(Path(p).resolve()), sys.argv[1:])
    evidence = Path(scratch_dir(prefix='tracr-real-check-'))
    results = []
    for mode in ['legacy', 'paginated']:
        results.append(run_case(binary, codex, evidence/mode, mode))
        (evidence/'results.json').write_text(json.dumps(results, indent=2)+'\n')
    results.append(run_new_case(binary, codex, evidence/'new-session'))
    (evidence/'results.json').write_text(json.dumps(results, indent=2)+'\n')
    print(json.dumps(results, indent=2))
    print('Real Codex scratch:', evidence)
    return exit_code(results)

if __name__ == '__main__':
    raise SystemExit(run_cli(main))
