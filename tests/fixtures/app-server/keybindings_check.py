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
        terminal.send(b"toggle workspace menu")
        terminal.expect("Filter toggle workspace menu")
        terminal.resize(20, 60)
        terminal.expect("[Change]")
        row = next(i for i in range(20) if "[Change]" in terminal.line(i))
        column = terminal.line(row).index("[Change]")
        terminal.send(f"\x1b[<0;{column + 1};{row + 1}M".encode())
        terminal.expect("Replace primary")
        terminal.send(b"\x1b[B\x1b[B\r")
        terminal.expect("Press the new alternate key")
        terminal.send(b"\x00")
        terminal.expect("Saved Toggle Workspace menu")
        assert tomllib.loads(config.read_text())["keybindings"]["drawer.toggle"] == ["Alt+`", "Ctrl+Space"]
        terminal.send(b"\r\r")
        terminal.expect("Press the new primary key")
        terminal.send(b"\x1b[21~")  # F10
        terminal.expect("Saved Toggle Workspace menu")
        assert "# my settings\n" in config.read_text()
        assert tomllib.loads(config.read_text())["keybindings"]["drawer.toggle"] == ["F10", "Ctrl+Space"]
    finally:
        terminal.close()

    terminal = Terminal(command, env=environment)
    try:
        terminal.send(b"g")
        terminal.expect("Open sessions (")
        terminal.send(b"g")
        terminal.wait(lambda: 'Open sessions (' not in terminal.text())
        terminal.send(b"\x1bg")
        terminal.expect("Open sessions (")
        terminal.send(b"\x1bg")
        terminal.wait(lambda: 'Open sessions (' not in terminal.text())

        terminal.workspace_tab("Search")
        terminal.create_session()
        terminal.expect("COMPOSER")
        inputs = root / "terminal-input.bin"
        terminal.send(b"g")
        terminal.wait(lambda: inputs.exists() and inputs.read_bytes().endswith(b"g"))
        before = inputs.read_bytes()
        terminal.send(b"\x1bg")
        terminal.expect("Open sessions (")
        terminal.send(b"\x1b")
        terminal.wait(lambda: "Open sessions (" not in terminal.text())
        terminal.send(b"\x1bg")
        terminal.expect("Open sessions (")
        terminal.send(b"\x1bg")
        terminal.wait(lambda: "Open sessions (" not in terminal.text())
        terminal.send(b"a")
        terminal.wait(lambda: inputs.read_bytes().endswith(b"a"))
        assert inputs.read_bytes() == before + b"a"

        terminal.send(b"\x00")
        terminal.expect('╭ Workspace')
        terminal.send(b"\x1b[21~")
        terminal.expect("COMPOSER")
        terminal.send(b"\x1b`a")
        terminal.wait(lambda: inputs.read_bytes().endswith(b"\x1b`a"))
    finally:
        terminal.close()

    remapped_config = root / "remapped.toml"
    remapped_config.write_text('[keybindings]\n"sessions.toggle" = ["Ctrl+g"]\n')
    terminal = Terminal([*command[:2], str(remapped_config), *command[3:]], env=environment)
    try:
        terminal.create_session()
        terminal.expect("COMPOSER")
        terminal.send(b"\x1bg")
        terminal.wait(lambda: inputs.read_bytes().endswith(b"\x1bg"))
        terminal.send(b"\x07")
        terminal.expect("Open sessions (")
        terminal.send(b"\x07")
        terminal.wait(lambda: "Open sessions (" not in terminal.text())
    finally:
        terminal.close()
