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

        terminal.wait(lambda: shows(1, 'Task second', '2m'))
        terminal.wait(lambda: shows(2, 'Sibling root', '5m'))
        input_age('child', 52)
        terminal.wait(lambda: shows(2, 'Across projects', '<1m'))
        heading, parent, child, peer, selected = terminal.activity_items()[:5]
        assert heading.split() == ['Sketches', 'Worktree']
        assert 'Task first' in parent and parent.rstrip().endswith('—')
        assert '└─' in child and 'Sibling root' in peer
        assert '> ' in selected and 'Task second' in selected
        assert len({len(row.rstrip()) for row in (parent, child, peer, selected)}) == 1
        terminal.wait(lambda: shows(2, 'Across projects', '1m'))

        def window(project, *titles):
            rows = terminal.activity_items()
            return (len(rows) > len(titles) and rows[0].split() == [project, 'Worktree']
                    and all(title in row for title, row in zip(titles, rows[1:])))

        # Two visible sessions per page. The cross-project child stays under Sketches.
        terminal.resize(7, 80)
        terminal.send(b'\x1b[H')
        terminal.wait(lambda: window('Sketches', 'Task first', 'Across projects'))
        terminal.send(b'\x1b[6~')
        terminal.wait(lambda: window('Sketches', 'Across projects', 'Sibling root')
                      and '> ' in terminal.activity_items()[2])
        terminal.send(b'\x1b[5~')
        terminal.wait(lambda: window('Sketches', 'Task first', 'Across projects')
                      and '> ' in terminal.activity_items()[1])

        # One visible session. Wheel scrolling leaves the cursor on Task first.
        terminal.resize(6, 80)
        terminal.send(b'\x1b[<65;10;3M')
        terminal.wait(lambda: window('Notes', 'Task second') and '> ' not in terminal.activity_items()[1])
        terminal.send(b'\x1b[<64;10;3M')
        terminal.wait(lambda: window('Sketches', 'Task first') and '> ' in terminal.activity_items()[1])
        terminal.send(b'\x1b[<65;10;3M')
        terminal.wait(lambda: window('Notes', 'Task second'))
        terminal.send(b'\x1b[<0;10;2M\x1b[<0;10;2m')  # Heading
        terminal.send(b'\x1b[<0;10;3M\x1b[<0;10;3m')  # Session
        terminal.wait(lambda: window('Notes', 'Task second') and '> ' in terminal.activity_items()[1])
    finally:
        terminal.close()
