import importlib.util
import itertools
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

helpers = Path(__file__).parent/'fixtures/app-server'
sys.path.insert(0, str(helpers))
spec = importlib.util.spec_from_file_location('real_check', helpers/'real_check.py')
live = importlib.util.module_from_spec(spec)
spec.loader.exec_module(live)

class AcceptanceTests(unittest.TestCase):
    def test_background_reattach_and_exit(self):
        class ExitTerminal:
            def __init__(self): self.sent = []; self.state = ''
            def send(self, data):
                self.sent.append(data)
                if data == b'\r' and self.state == '› /exit':
                    self.state = 'Projects'
                else:
                    self.state = {b'\x02': 'Open here', b'\x1b~': 'Activity panel (1)',
                                  b'\r': 'Coding session', b'\x15/exit': '› /exit'}[data]
            def workspace_visible(self): return self.state in ('Open here', 'Projects')
            def expect_focus(self, tab): assert self.state == tab
            def expect(self, text): assert text in self.state
            def text(self): return self.state
            def wait(self, predicate, timeout=15): assert predicate()
        terminal = ExitTerminal()
        with patch.object(live.time, 'monotonic', side_effect=itertools.count()):
            live.return_to_browser(terminal)
        self.assertEqual(terminal.sent, [b'\x02', b'\x1b~', b'\r', b'\x15/exit', b'\r'])

    def test_history_uses_fixture_messages_not_turn_completion_marker(self):
        expected = ['Remember the project.', 'The project is here.']
        self.assertFalse(live.history_visible('Synthetic fixture complete.', expected))
        self.assertFalse(live.history_visible(expected[0], expected))
        self.assertTrue(live.history_visible('Remember the project. The project is here.', expected))
        self.assertFalse(live.history_visible('anything', []))
        self.assertTrue(live.history_visible('Project /scratch/_name_/file.txt.',
                                           ['Project `/scratch/_name_/file.txt`.']))
        self.assertFalse(live.history_visible('Project /scratch/name/file.txt.',
                                            ['Project `/scratch/_name_/file.txt`.']))

    def test_cleanup_waits_for_async_shutdown_but_still_rejects_survivors(self):
        import types
        for clock, processes, succeeds in [
                ([0, 6, 6, 7, 7], [[10], [10], []], True),
                ([0, 31, 31], [[10], [10]], False)]:
            with self.subTest(succeeds=succeeds), tempfile.TemporaryDirectory() as temp, \
                    patch.object(live, 'owned_daemons', side_effect=processes), \
                    patch.object(live.subprocess, 'run', return_value=types.SimpleNamespace(returncode=0, stdout='stopped', stderr='')), \
                    patch.object(live.time, 'monotonic', side_effect=clock), \
                    patch.object(live.time, 'sleep'):
                if succeeds:
                    self.assertEqual(live.stop_daemons('/codex', {}, Path(temp))['shutdown_seconds'], 7)
                else:
                    with self.assertRaisesRegex(AssertionError, 'survived 30-second'):
                        live.stop_daemons('/codex', {}, Path(temp))

    def test_status_submission_waits_for_each_composer_edit(self):
        class Composer:
            def __init__(self):
                self.prefix = ''
                self.output = bytearray()
                self.acknowledged = True
                self.submitted = False
            def send(self, data):
                assert self.acknowledged
                if data == b'\r':
                    assert self.prefix == '/status'
                    self.submitted = True
                else:
                    self.prefix += data.decode()
                    self.output.extend(data)
                    self.acknowledged = False
            def text(self):
                return 'Session: abc Directory: /fixture' if self.submitted else '› ' + self.prefix
            def wait(self, predicate):
                assert predicate()
                self.acknowledged = True
        composer = Composer()
        live.submit_status(composer)
        self.assertTrue(composer.submitted)

    def test_updater_cleanup_checks_identity_and_only_signals_owned_process(self):
        import json
        import os
        import subprocess
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            folder = home/'codex/app-server-daemon'
            folder.mkdir(parents=True)
            owned = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)', 'app-server'],
                                     env={**os.environ, 'CODEX_HOME':str(home/'codex')})
            unrelated = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)', 'app-server'],
                                         env={**os.environ, 'CODEX_HOME':str(home/'other')})
            try:
                stat = (Path('/proc')/str(owned.pid)/'stat').read_text().rsplit(')',1)[1].split()
                record = {'pid':owned.pid, 'processIdentity':{'startTicks':int(stat[19])+1,
                    'bootId':Path('/proc/sys/kernel/random/boot_id').read_text().strip()}}
                (folder/'daemon-updater.pid').write_text(json.dumps(record))
                with self.assertRaisesRegex(AssertionError, 'identity changed'):
                    live.stop_owned_updater(home)
                self.assertIsNone(owned.poll())
                record['processIdentity']['startTicks'] -= 1
                (folder/'daemon-updater.pid').write_text(json.dumps(record))
                self.assertEqual(live.stop_owned_updater(home), owned.pid)
                owned.wait(timeout=5)
                self.assertIsNone(unrelated.poll())
            finally:
                for process in [owned, unrelated]:
                    if process.poll() is None:
                        process.terminate()
                    process.wait(timeout=5)

    def test_failure_precedence(self):
        self.assertEqual(live.exit_code([{'status':'passed'}]), 0)
        self.assertEqual(live.exit_code([{'status':'blocked'}]), 2)
        self.assertEqual(live.exit_code([{'status':'blocked'}, {'status':'failed'}]), 1)
        self.assertEqual(live.failure(AssertionError('wrong thread')), 'failed')
        self.assertEqual(live.failure(TimeoutError('timeout')), 'failed')
        self.assertEqual(live.failure(live.Blocked('trust')), 'blocked')

    def test_startup_rejection_is_narrow(self):
        self.assertIsNotNone(live.startup_blocker('app-server socket: Operation not permitted'))
        self.assertIsNone(live.startup_blocker('Something else: Operation not permitted'))
        self.assertIsNotNone(live.startup_blocker('Do you trust this folder?'))

    def test_status_checks_identity_and_directory(self):
        live.verify_status('Session: abc Directory: /tmp/project', 'abc', '/tmp/project')
        for text in ['Session: other Directory: /tmp/project', 'Session: abc Directory: /tmp/other', 'welcome']:
            with self.assertRaises(AssertionError):
                live.verify_status(text, 'abc', '/tmp/project')

    def test_inventory_checks_metadata(self):
        row = {'key':{'native_id':'abc'}, 'cwd':'/tmp/project', 'archived':False}
        live.verify_inventory({'complete':True, 'sessions':[row]}, 'abc', '/tmp/project')
        for mutation in [{'cwd':'/other'}, {'archived':True}, {'key':{'native_id':'other'}}]:
            with self.assertRaises(AssertionError):
                live.verify_inventory({'complete':True, 'sessions':[{**row, **mutation}]}, 'abc', '/tmp/project')

    def test_readiness_and_stale_output(self):
        good = 'Projects Sessions ? Actions ID: abc Folder: /project Resume: Enter'
        self.assertTrue(live.ready(good, 'abc', '/project'))
        self.assertFalse(live.ready(good+' Fetching metadata', 'abc', '/project'))
        terminal = live.Terminal.__new__(live.Terminal)
        terminal.output = bytearray(b'Synthetic fixture complete.')
        mark = len(terminal.output)
        terminal.output.extend(b'new screen')
        self.assertNotIn('Synthetic', live.screen_since(terminal, mark))
        self.assertIn('new screen', live.screen_since(terminal, mark))
        self.assertIn(b'Synthetic', terminal.output)

    def test_cases_reset_state_on_fixture_failure(self):
        with tempfile.TemporaryDirectory() as temp, patch.object(live.probe, 'prepare_fixture', side_effect=AssertionError('invalid fixture')):
            one = live.run_case('/tracr', '/codex', Path(temp)/'a', 'legacy')
            one['version'] = 'should not leak'
            two = live.run_case('/tracr', '/codex', Path(temp)/'b', 'paginated')
            self.assertIsNone(two['version'])
            self.assertIsNone(two['session_id'])
            self.assertEqual(two['status'], 'failed')

    def test_terminal_early_exit_fails_promptly(self):
        terminal = live.Terminal([sys.executable, '-c', 'pass'], start_tab=None)
        try:
            with self.assertRaises(RuntimeError):
                terminal.expect('never emitted')
        finally:
            terminal.close()

class SimulatedFlowTests(unittest.TestCase):
    def exercise(self, scenario):
        import json
        import types
        from contextlib import ExitStack
        real_terminal = live.Terminal
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)/'case'
            home.mkdir()
            (home/'codex').mkdir()
            executable = Path(temp)/'codex'
            executable.write_bytes(b'fake executable fingerprint')
            cwd = str(home/'old')
            header = f'╭─[  Projects  ]─[  Sessions  ]─[    Git     ]─{cwd}╮'
            browser = f'{header} ? Actions ID: abc Folder: {cwd} Resume: Enter'
            class FakeTerminal:
                def __init__(self, *args):
                    self.output = bytearray(browser.encode())
                    self.child = types.SimpleNamespace(pid=50, returncode=0)
                    self.master = 3
                    self.state = browser
                    self.tab = 'Sessions'
                    self.interrupts = 0
                    self.refreshing = False
                def workspace_visible(self):
                    return header in self.state
                def workspace_header(self):
                    return (0, header) if self.workspace_visible() else None
                def expect_focus(self, tab):
                    assert self.workspace_visible() and self.tab == tab
                def workspace_tab(self, tab):
                    assert self.workspace_visible()
                    self.tab = tab
                def text(self):
                    return self.state
                def send(self, data):
                    if data == b'\r' and self.state == '› /exit':
                        self.state = browser
                        self.tab = 'Projects'
                    elif data == b'\r':
                        self.state = 'Coding session'
                        self.output.extend(b'Coding session')
                        message = ('app-server socket: Operation not permitted' if scenario == 'blocked' else 'Synthetic fixture complete.')
                        if scenario == 'timeout': message = 'No recognized startup state'
                        self.output.extend(message.encode())
                    elif data == b'/status\r':
                        identity = 'wrong' if scenario == 'wrong-session' else 'abc'
                        directory = '/wrong' if scenario == 'wrong-directory' else cwd
                        self.output.extend(f' Session: {identity} Directory: {directory}'.encode())
                    elif data == b'\x02': self.state = browser + ' Open here'
                    elif data == b'\x1b~': self.state = 'Activity panel (1)'
                    elif data == b'\x15/exit': self.state = '› /exit'
                def action(self, label):
                    assert label == 'Refresh sessions'
                    self.output.extend(b'refreshing')
                    self.state = 'refreshing'
                    self.refreshing = True
                def wait(self, predicate, timeout=15):
                    if predicate(): return
                    if self.refreshing:
                        self.state = browser
                        self.refreshing = False
                    if not predicate(): raise AssertionError('unexplained timeout')
                def expect(self, expected):
                    self.wait(lambda: expected in self.state)
                def inspect(self, expected):
                    assert expected in self.state
                def finish(self):
                    pass
                def close(self):
                    if scenario == 'cleanup': raise AssertionError('cleanup failed')
            fixture = {'env': {}, 'baseline': {'id':'abc'}, 'expected_messages':['Synthetic fixture complete.']}
            listing = {'complete':True, 'sessions':[{'key':{'native_id':'abc'}, 'cwd':cwd, 'archived':False}]}
            def screen(terminal, mark):
                view = real_terminal.__new__(real_terminal)
                view.output = terminal.output[mark:]
                return view.text()
            with ExitStack() as stack:
                stack.enter_context(patch.object(live.probe, 'prepare_fixture', return_value=fixture))
                stack.enter_context(patch.object(live.subprocess, 'check_output', return_value='codex test'))
                stack.enter_context(patch.object(live.subprocess, 'run', return_value=types.SimpleNamespace(returncode=0, stdout=json.dumps(listing), stderr='')))
                stack.enter_context(patch.object(live, 'Terminal', FakeTerminal))
                stack.enter_context(patch.object(live, 'screen_since', side_effect=screen))
                def status(terminal):
                    terminal.send(b'/status\r')
                    return screen(terminal, 0)
                stack.enter_context(patch.object(live, 'submit_status', side_effect=status))
                stack.enter_context(patch.object(live.time, 'monotonic', side_effect=itertools.count()))
                stack.enter_context(patch.object(live.os, 'tcgetpgrp', return_value=50))
                stack.enter_context(patch.object(live, 'stop_daemons', return_value={'observed_pids':[]}))
                return live.run_case('/tracr', str(executable), home, 'legacy')

    def test_simulated_success_and_failure_phases(self):
        for scenario, expected in [('success','passed'), ('blocked','blocked'), ('timeout','failed'),
                                   ('wrong-session','failed'), ('wrong-directory','failed'), ('cleanup','failed')]:
            with self.subTest(scenario=scenario):
                result = self.exercise(scenario)
                self.assertEqual(result['status'], expected, result)


if __name__ == '__main__':
    unittest.main()
