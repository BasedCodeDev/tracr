"""Disposable Codex providers, projects and terminals for release acceptance tests."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time

from pty_support import Terminal

binary = str(Path(sys.argv[1]).resolve())
fake = Path(__file__).with_name('release_fake.py').resolve()
active = {'type': 'active', 'activeFlags': []}


def settings(home, **changes):
    native = home / 'native.json'
    state = json.loads(native.read_text()) if native.exists() else {}
    state.update(changes)
    staging = native.with_suffix('.tmp')
    staging.write_text(json.dumps(state))
    staging.replace(native)


def fixture(root, cwd, title, **extra):
    home = root / title
    home.mkdir()
    settings(home, cwd=str(cwd), title=title, loaded=True, **extra)
    return home


def state(home):
    return json.loads((home / 'native.json').read_text())


def resumes(home):
    return sum(
        json.loads(line)['method'] == 'thread/resume'
        for line in (home / 'live_requests.jsonl').read_text().splitlines()
    )


def snapshots(homes):
    return {home: (home / 'sessions/fixture.jsonl').read_bytes() for home in homes}


def verify_conversations(saved, locations):
    assert snapshots(saved) == saved
    for home, cwd in locations.items():
        assert state(home)['cwd'] == str(cwd)
        assert cwd.is_dir()
        methods = {
            json.loads(line)['method'] for line in (home / 'requests.jsonl').read_text().splitlines()
        }
        assert methods <= {'initialize', 'thread/list', 'thread/read', 'thread/turns/list'}, methods


def scroll_pages(t, pages, title):
    def contents():
        t.text()
        rows, cols = t.dimensions
        lines = [''.join(t.cells.get((y, x), ' ') for x in range(cols)) for y in range(rows)]
        for y, line in enumerate(lines):
            left = line.find(f'╭ {title} ')
            right = line.find('╮', left + 1)
            if left >= 0 and right > left:
                body = []
                for row in lines[y + 1:]:
                    if row[left] != '│':
                        break
                    body.append(row[left + 1:right].strip())
                return ' '.join(body)
        return ''

    screenshots = [contents()]
    for _ in range(pages):
        t.send(b'\x1b[6~')
        deadline = time.monotonic() + 1
        t.wait(lambda: contents() != screenshots[-1] or time.monotonic() >= deadline)
        screen = contents()
        if screen == screenshots[-1]:
            break
        screenshots.append(screen)
    return ' '.join(screenshots)


def environment(root):
    env = os.environ.copy()
    env.pop('TRACR_DEV_CONTROL', None)
    return {
        **env,
        'HOME': str(root),
        'XDG_CONFIG_HOME': str(root / 'config'),
        'XDG_CACHE_HOME': str(root / 'cache'),
        'XDG_STATE_HOME': str(root / 'state'),
        'GIT_CEILING_DIRECTORIES': str(root),
        'GIT_CONFIG_GLOBAL': '/dev/null',
        'GIT_CONFIG_NOSYSTEM': '1',
    }


def terminal(root, cwd, homes):
    args = [binary, '--codex-bin', str(fake)]
    for home in homes:
        args.extend(['--codex-home', str(home)])
    return Terminal([*args, str(cwd)], environment(root))


def repo(root):
    project = root / 'project'
    project.mkdir()
    git(project, 'init', '-qb', 'main')
    # Keep the deferred project setup dialog out of the release key sequences.
    project_dir = project / '.aiproj'
    project_dir.mkdir()
    (project_dir / 'project').write_text('version = 1\n')
    git(project, 'add', '.aiproj/project')
    git(project, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
        'commit', '-qm', 'Idle release fixture')
    return project


def git(project, *args):
    subprocess.run(['git', '-C', str(project), *args], check=True, capture_output=True,
                   env=environment(project.parent))


def expect_stop_row(t, title, step, *, activity=False):
    def visible():
        if activity:
            rows = t.activity_items()
            for index, row in enumerate(rows):
                prefix, separator, status = row.partition(f'{title} · ')
                if not separator:
                    continue
                column = len(prefix + separator)
                parts = [status.strip()]
                # Activity aligns wrapped feedback with the first status character.
                # The next session starts a new row with its own title and separator.
                for line in rows[index + 1:]:
                    if line[:column].strip() or not line[column:].strip() or ' · ' in line:
                        break
                    parts.append(line[column:].strip())
                if step in ' '.join(parts):
                    return True
            return False
        if '╭ Workspace' not in t.text():
            return False
        height, width = t.dimensions
        rows = (''.join(t.cells.get((y, x), ' ') for x in range(width))
                for y in range(height))
        return any(step in row.partition(f'{title} · ')[2] for row in rows)

    t.wait(visible)


def expect_workspace_message(t, message):
    # Match a complete reason even when the Workspace wraps its text.
    def visible():
        t.text()
        lines = []
        for y in range(t.dimensions[0]):
            row = ''.join(t.cells.get((y, x), ' ') for x in range(t.dimensions[1])).strip()
            lines.append(row.strip('│ ').strip())
        return message in ' '.join(' '.join(lines).split())

    t.wait(visible)
