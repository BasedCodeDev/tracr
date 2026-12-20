"""Verify the workspace moves a loaded standalone session through its owner."""
import json
from pathlib import Path
import sys
import tempfile
from pty_support import Terminal


def check(binary, initial, *, cancel=False):
    fake = Path(__file__).with_name('release_fake.py').resolve()
    with tempfile.TemporaryDirectory(prefix='tracr-live-relink-') as tmp:
        root = Path(tmp)
        home, old, target = (root / name for name in ('codex', 'old', 'new'))
        for directory in (home, old, target):
            directory.mkdir()
        native = home / 'native.json'
        original = {**initial, 'cwd': str(old), 'loaded': True}
        native.write_text(json.dumps(original))
        # A scratch directory under a checkout must not enroll this fake
        # session for transcript capture between preview and confirmation.
        env = {'HOME': str(root), 'XDG_STATE_HOME': str(root / 'state'),
               'PATH': '/usr/bin:/bin', 'GIT_CEILING_DIRECTORIES': str(root)}
        command = [str(Path(binary).resolve()), '--codex-home', str(home), '--codex-bin', str(fake), str(old)]
        t = Terminal(command, env)
        try:
            t.inspect('ID: session')
            t.action('Move session')
            t.expect('Review move')
            t.send(b'\t' + str(target).encode() + b'\r')
            t.expect('Move through the loaded session')
            t.expect('Enter confirms')
            assert json.loads(native.read_text()) == original
            t.send(b'\x1b' if cancel else b'\r')
            if cancel:
                t.expect('Review move')
                t.send(b'\x1b')
                t.wait(lambda: 'Review move' not in t.text())
            else:
                t.expect('Session relinked and verified.')
            assert json.loads(native.read_text()) == {**original, 'cwd': str(old if cancel else target)}
            requests = [json.loads(line)['method'] for line in (home / 'live_requests.jsonl').read_text().splitlines()]
            assert requests.count('thread/settings/update') == int(not cancel)
            assert 'turn/interrupt' not in requests and 'thread/backgroundTerminals/terminate' not in requests
            t.finish()
        finally:
            t.close()


if __name__ == '__main__':
    for attached in (False, True):
        check(sys.argv[1], {'attached': attached})
    check(sys.argv[1], {'attached': True}, cancel=True)
    print('Loaded and attached standalone sessions move after one confirmation.')
