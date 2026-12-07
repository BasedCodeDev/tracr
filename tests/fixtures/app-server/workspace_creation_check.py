"""Verify creating a checkout and retrying only its session launch."""
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

from pty_support import Terminal, fixture_daemon


def git(repo, *args):
    return subprocess.check_output(["git", "-C", str(repo), *args], text=True).strip()


def open_form(terminal, text):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        terminal.send(b"\x1b[21~")
        try:
            terminal.wait(lambda: text in terminal.text(), timeout=.4)
            return
        except AssertionError:
            pass
    raise AssertionError(terminal.text())


binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="tracr-workspace-create-") as directory:
    root = Path(directory)
    repo = root / "repo"
    repo.mkdir()
    git(repo, "init", "-q")
    git(repo, "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
        "commit", "--allow-empty", "-qm", "Workspace creation check")
    head = git(repo, "rev-parse", "HEAD")
    fake = root / "codex"
    shutil.copyfile(Path(__file__).with_name("fake.py"), fake)
    fake.chmod(0o755)
    homes = [root / "one", root / "two"]
    config = root / "config.toml"
    config.write_text('[keybindings]\n"worktree.create" = ["F10"]\n')
    args = [binary, "--config", str(config), "--codex-bin", str(fake)]
    for home in homes:
        home.mkdir()
        fixture_daemon(home)
        (home / "fake.json").write_text(json.dumps({"read_cwd": str(repo)}))
        args += ["--codex-home", str(home)]
    t = Terminal([*args, str(repo)], start_tab=None, keep_project_prompt=True)
    try:
        t.expect("Create agent project?")
        t.send(b"\x1b")
        t.wait(lambda: "Create agent project?" not in t.text())
        t.expect_focus("Sessions")
        t.workspace_tab("Git")
        t.expect_selected_commit("Workspace creation check")
        open_form(t, "Choose session configuration")
        t.send(b"\x1b")
        t.wait(lambda: "Choose session configuration" not in t.text())
        assert not (repo / ".worktrees").exists()

        open_form(t, "Choose session configuration")
        t.send(b"\x1b[F\r")
        t.expect("Starting commit:")
        t.send(b"retry-launch\r\r")
        t.expect(">[ Create worktree ]")
        fake.chmod(0o644)
        t.send(b"\r")
        t.expect("Retry session")
        target = repo / ".worktrees/retry-launch"
        assert git(target, "rev-parse", "HEAD") == head
        inventory = git(repo, "worktree", "list", "--porcelain")
        fake.chmod(0o755)
        t.send(b"\r")
        t.expect("FAKE CODING SESSION")
        assert json.loads((homes[1] / "launch.json").read_text())["cwd"] == str(target)
        assert not (homes[0] / "launch.json").exists()
        assert git(repo, "worktree", "list", "--porcelain") == inventory
    finally:
        t.close()
print("Workspace worktree configuration, launch failure and session retry passed")
