"""Exercise live folder-scoped queries, root search and result actions in Workspace."""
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
    t = Terminal([binary, "browse", "--fixture", str(catalog), str(first)], start_tab='Folders')
    try:
        t.expect_focus("Folders")
        def alt_hints():
            t.text()
            rows, cols = t.dimensions
            lines = ["".join(t.cells.get((y, x), " ") for x in range(cols)) for y in range(rows)]
            for y, line in enumerate(lines):
                x = line.find("Search")
                if x >= 0 and line[x + 7:x + 13].strip() == "Git":
                    return lines[y - 1][x:x + 6].strip(), lines[y - 1][x + 7:x + 13].strip()
            return None

        t.send(b"\x1b3")
        t.expect_focus("Folders")
        t.send(b"\x1b[57443;3:1u")
        t.wait(lambda: alt_hints() == ("2", ""))
        t.send(b"\x1b[57443;1:3u")
        t.wait(lambda: alt_hints() != ("2", ""))
        t.send(b"\x1b[57443;3:1u")
        t.wait(lambda: alt_hints() == ("2", ""))
        t.send(b"\x1b[O")
        t.wait(lambda: alt_hints() != ("2", ""))
        t.send(b"\x1b[I")

        def results(folder, present, absent=()):
            def matches():
                screen = t.text()
                return ("Folder search · New session in " + str(folder) + " " in screen
                        and all(title in screen for title in present)
                        and all(title not in screen for title in absent))
            t.wait(matches)

        # Search is already visible beneath the focused tree on a fresh launch.
        results(first, ["Alpha local", "Second local"], ["Alpha elsewhere"])
        t.send(b"\x1b[B")
        results(other, ["Alpha elsewhere"], ["Alpha local", "Second local"])
        t.send(b"\x1b2/Alpha")
        results(other, ["Alpha elsewhere"], ["Alpha local", "Second local"])
        t.send(b"\x1b1\x1b[A")
        results(first, ["Alpha local"], ["Alpha elsewhere", "Second local"])

        # Both virtual groups precede the physical root. Move directly between
        # projects, then back to the root while preserving the same query.
        for key, group in [(b"\x1b[H", "Unlinked folders"), (b"\x1b[B", "Unknown folders")]:
            t.send(key)
            t.expect("> " + group)
        t.send(b"\x1b[B")
        results("/", ["Alpha local", "Alpha elsewhere"], ["Second local"])
        t.send(b"\x1b2")
        results("/", ["Alpha local", "Alpha elsewhere"], ["Second local"])
        t.send(b"`")
        t.expect("Alpha`")
        t.expect("No matching sessions")
        t.send(b"\x15Alpha\x02\x1b[H")
        t.expect("Alpha elsewhere")
        t.send(b"i")
        t.expect("Session information")
        t.send(b"\x1b1")
        t.expect("Session information")
        t.send(b"\x1b[F")
        t.expect("Session ID 3")
        t.send(b"`")
        t.wait(lambda: "Session information" not in t.text())
        t.send(b"?")
        t.expect("Actions")
        t.send(b"?")
        t.finish()
    finally:
        t.close()
print("Workspace directory selection, root search and result actions passed")
