"""Exercise key capture and child-terminal routing with an isolated Tracr config."""
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import tomllib

from pty_support import Terminal


with tempfile.TemporaryDirectory(prefix="tracr-bindings-") as directory:
    root = Path(directory)
    project = root / "project"
    project.mkdir()
    config = root / "config.toml"
    config.write_text("# my settings\n")
    fake = root / "fake"
    shutil.copyfile(Path(__file__).with_name("fake.py"), fake)
    fake.chmod(0o755)
    (root / "fake.json").write_text(json.dumps({
        "scroll_fixture": True, "read_cwd": str(project),
    }))
    command = [str(Path(sys.argv[1]).resolve()), "--config", str(config),
               "--codex-bin", str(fake), "--codex-home", directory, str(project)]
    environment = dict(os.environ)
    environment.pop("TRACR_DEV_CONTROL", None)
    terminal = Terminal(command, env=environment)
    try:
        terminal.action("Keyboard shortcuts")
        terminal.expect("Description")
        terminal.send(b"toggle tracr drawer")
        terminal.expect("Filter toggle tracr drawer")
        terminal.resize(20, 60)
        terminal.expect("[Change]")
        row = next(i for i in range(20) if "[Change]" in terminal.line(i))
        column = terminal.line(row).index("[Change]")
        terminal.send(f"\x1b[<0;{column + 1};{row + 1}M".encode())
        terminal.expect("Replace primary")
        terminal.send(b"\x1b[B\x1b[B\r")
        terminal.expect("Press the new alternate key")
        terminal.send(b"\x00")
        terminal.expect("Saved Toggle Tracr drawer")
        assert tomllib.loads(config.read_text())["keybindings"]["drawer.toggle"] == ["Alt+`", "Ctrl+Space"]
        terminal.send(b"\r\r")
        terminal.expect("Press the new primary key")
        terminal.send(b"\x1b[21~")  # F10
        terminal.expect("Saved Toggle Tracr drawer")
        assert "# my settings\n" in config.read_text()
        assert tomllib.loads(config.read_text())["keybindings"]["drawer.toggle"] == ["F10", "Ctrl+Space"]
    finally:
        terminal.close()

    terminal = Terminal(command, env=environment)
    try:
        terminal.send(b"n")
        terminal.expect("COMPOSER")
        terminal.send(b"\x00")
        terminal.wait(terminal.drawer_focused)
        terminal.send(b"\x1b[21~")
        terminal.expect("COMPOSER")
        terminal.send(b"\x1b`a")
        inputs = root / "terminal-input.bin"
        terminal.wait(lambda: inputs.exists() and inputs.read_bytes().endswith(b"\x1b`a"))
    finally:
        terminal.close()
