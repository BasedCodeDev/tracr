"""Exercise folder selection, scoped and global queries, and result actions through the Workspace menu."""
import json
import sys
import tempfile
from pathlib import Path

from pty_support import Terminal


binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="tracr-workspace-search-") as directory:
    root = Path(directory)
    first, other = root / "one", root / "two"
    first.mkdir()
    other.mkdir()
    def session(i, folder, title):
        return {"key": {"provider": "codex", "source_id": "fixture", "native_id": str(i)},
                "cwd": str(folder), "title": title, "created_at": i, "updated_at": i, "archived": False}
    catalog = root / "catalog.json"
    catalog.write_text(json.dumps({"sessions": [
        session(1, first, "Alpha local"), session(2, first, "Second local"), session(3, other, "Alpha elsewhere")]}))
    t = Terminal([binary, "browse", "--fixture", str(catalog), str(first)], start_in_sessions=False)
    try:
        t.expect_focus("Folders")
        t.send(b"\r")
        t.expect("New session in " + str(first))
        t.expect("Alpha local")
        t.expect("Second local")
        assert "Alpha elsewhere" not in t.text()
        t.send(b"/Alpha")
        t.wait(lambda: "Second local" not in t.text() and "Alpha local" in t.text())
        t.send(b"\x07")
        t.expect("Alpha elsewhere")
        t.expect("Global search")
        t.expect("New session in " + str(first))
        t.send(b"\x02\x1b[H")
        t.send(b"i")
        t.expect("Session information")
        t.expect("Alpha elsewhere")
        t.send(b"\x1b[F")
        t.expect("Session ID 3")
        t.send(b"i")
        t.wait(lambda: "Session information" not in t.text())
        t.send(b"\x07")
        t.wait(lambda: "Folder search" in t.text() and "Alpha elsewhere" not in t.text())
        t.send(b"?")
        t.expect("Actions")
        t.send(b"?")
        t.finish()
    finally:
        t.close()
print("Workspace folder and global search, keyboard focus and result actions passed")
