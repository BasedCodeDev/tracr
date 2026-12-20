"""Check outer OSC titles independently of the rendered terminal cells."""
import json
import os
from pathlib import Path
import re
import shutil
import sys
import tempfile
import time
from pty_support import Terminal

binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='tracr-title-') as tmp:
    home = Path(tmp)
    folder = home / 'listed'
    folder.mkdir()
    fake = home / 'fake'
    shutil.copyfile(Path(__file__).with_name('fake.py'), fake)
    fake.chmod(0o755)

    def status(kind, *flags):
        live = {'first': {'type': kind, 'activeFlags': flags}}
        staging = home / 'fake.tmp'
        staging.write_text(json.dumps(dict(live_enabled=True, live_threads=live, read_cwd=str(folder))))
        staging.replace(home / 'fake.json')

    status('active')
    env = os.environ.copy()
    env.pop('HYPRLAND_INSTANCE_SIGNATURE', None)
    t = Terminal([binary, '--codex-home', tmp, '--codex-bin', str(fake), str(folder)], env)

    def titles():
        return [x.decode() for x in re.findall(rb'\x1b\]2;([^\x1b]*)\x1b\\', t.output)]

    try:
        t.expect('Running')
        t.send(b'\r')
        t.expect('FAKE CODING SESSION')
        t.send(b'\x1b[O')  # Focus out
        start = len(titles())
        t.wait(lambda: len(titles()) >= start + 4 and len({f[2:] for f in titles()[-4:]}) == 1)
        frames = titles()[-4:]
        base = frames[0][2:]
        assert len({f[0] for f in frames}) >= 4 and all(
            f[0] in '⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏' and f[1:] == ' ' + base for f in frames), frames
        status('active', 'waitingOnApproval')
        t.wait(lambda: titles()[-1] == '? ' + base)
        status('systemError')
        t.wait(lambda: titles()[-1] == '! ' + base)
        status('active')
        t.wait(lambda: titles()[-1].startswith('⠋ '))
        status('idle')
        t.wait(lambda: titles()[-1] == '✓ ' + base)
        t.send(b'\x1b[I')  # Focus in
        t.wait(lambda: titles()[-1] == base)
        count = len(titles())
        until = time.monotonic() + .4
        t.wait(lambda: time.monotonic() >= until)
        assert len(titles()) == count, titles()[count:]
        print('Window title activity passed')
    finally:
        t.close()
