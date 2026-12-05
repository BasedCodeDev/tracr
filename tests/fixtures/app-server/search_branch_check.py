"""Refresh branch details for a nested result while Search stays open."""
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

from pty_support import Terminal


binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="search-") as directory:
    root = Path(directory)
    main = root / "project"
    topic = root / "topic"
    main.mkdir()
    env = {**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null",
           "GIT_CEILING_DIRECTORIES": str(root.parent)}

    env.pop("TRACR_DEV_CONTROL", None)

    def git(cwd, *args):
        subprocess.run(["git", "-C", str(cwd), "-c", "user.name=Test",
                        "-c", "user.email=test@example.invalid", *args],
                       check=True, capture_output=True, env=env)

    git(main, "init", "-qb", "main")
    git(main, "commit", "--allow-empty", "-qm", "base")
    git(main, "worktree", "add", "-qb", "topic", str(topic))
    git(topic, "commit", "--allow-empty", "-qm", "topic work")
    nested = topic / "src"
    nested.mkdir()
    catalog = root / "catalog.json"
    catalog.write_text(json.dumps({"sessions": [{
        "key": {"provider": "codex", "source_id": "fixture", "native_id": "topic"},
        "cwd": str(nested), "title": "Nested result", "created_at": 1, "updated_at": 1,
        "archived": False}]}))
    # The scoped parent is outside Git. Only its Search result belongs to the repo.
    t = Terminal([binary, "browse", "--fixture", str(catalog), str(root)], env, size=(48, 420))
    try:
        t.expect("Nested result")
        t.expect("⑂ topic · " + str(nested))
        git(main, "merge", "--no-ff", "-qm", "merge topic", "topic")
        t.expect("⑃ topic · " + str(nested))
        git(topic, "commit", "--allow-empty", "-qm", "reopen topic")
        t.expect("⑂ topic · " + str(nested))
        t.finish()
    finally:
        t.close()
print("Search tracked the open, merged and reopened checkout in place")
