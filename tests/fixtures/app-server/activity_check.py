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
        def shows(index, title, age):
            rows = terminal.activity_items()
            return len(rows) > index and title in rows[index] and rows[index].rstrip().endswith(age)

        terminal.wait(lambda: shows(2, 'Task second', '2m'))
        terminal.wait(lambda: shows(4, 'Sibling root', '5m'))
        input_age('child', 52)
        terminal.wait(lambda: shows(3, 'Across projects', '<1m'))
        heading, first, parent, child, peer, second, selected = terminal.activity_items()[:7]
        assert heading.split() == ["Project", "Worktree"]
        assert first.strip() == 'Sketches' and second.strip() == 'Notes'
        assert 'Task first' in parent and parent.rstrip().endswith('—')
        assert '└─' in child and 'Sibling root' in peer
        assert '> ' in selected and 'Task second' in selected
        assert len({len(row.rstrip()) for row in (parent, child, peer, selected)}) == 1
        terminal.wait(lambda: shows(3, 'Across projects', '1m'))
        terminal.resize(7, 80)
        terminal.send(b'\x1b[F')
        terminal.wait(lambda: terminal.activity_items()[0].split() == ['Project', 'Worktree']
                      and any('> ' in row and 'Task second' in row for row in terminal.activity_items()))
        terminal.send(b'\x1b[H')
        terminal.wait(lambda: terminal.activity_items()[0].split() == ['Project', 'Worktree']
                      and any('> ' in row and 'Task first' in row for row in terminal.activity_items()))
    finally:
        terminal.close()
