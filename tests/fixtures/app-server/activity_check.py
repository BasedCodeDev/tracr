"""Check live Activity ordering, selection and ages with a real Tracr terminal."""
import json
import os
from pathlib import Path
import sys
import tempfile
import time

from pty_support import Terminal


with tempfile.TemporaryDirectory(prefix='tracr-activity-') as directory:
    home = Path(directory)
    main = home / 'Sketches'
    other = home / 'Notes'
    main.mkdir()
    other.mkdir()
    config = home / 'config.toml'
    config.touch()
    (home / 'fake.json').write_text(json.dumps(dict(
        db_folders={'first': str(main), 'second': str(other)},
        extra_threads=[
            dict(id='child', name='Across projects', parentThreadId='first', cwd=str(other)),
            dict(id='peer', name='Sibling root', cwd=str(main)),
        ],
        live_threads={name: dict(type='idle') for name in ('second', 'child', 'peer')},
    )))
    binary = str(Path(sys.argv[1]).resolve())
    fake = str(Path(__file__).with_name('fake.py').resolve())
    terminal = Terminal([binary, '--config', str(config), '--codex-home', directory,
                         '--codex-bin', fake, str(main)],
                        env={**os.environ, 'GIT_CEILING_DIRECTORIES': directory})
    try:
        terminal.send(b'\x1b~')
        terminal.expect('Activity panel (3)')
        terminal.select_open_session('Task second')

        def input_age(session, seconds):
            with (home / 'history.jsonl').open('a') as history:
                print(json.dumps(dict(session_id=session, ts=int(time.time()) - seconds,
                                      text='Follow up')), file=history)

        input_age('second', 120)
        input_age('peer', 300)
        terminal.wait(lambda: 'Task second 2m' in terminal.activity_items()[0])
        terminal.wait(lambda: 'Sibling root 5m' in terminal.activity_items()[1])
        input_age('child', 52)
        terminal.wait(lambda: 'Across projects <1m' in terminal.activity_items()[1])
        parent, child, peer, selected = terminal.activity_items()[:4]
        assert 'Task first —' in parent and 'Sketches' in parent, parent
        assert '└─' in child and 'Notes' not in child, child
        assert 'Sibling root 5m' in peer and 'Sketches' not in peer, peer
        assert '> ' in selected and 'Task second 2m' in selected and 'Notes' in selected, selected
        terminal.wait(lambda: 'Across projects 1m' in terminal.activity_items()[1])
    finally:
        terminal.close()
