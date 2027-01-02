# Follow session checkouts in terminal views

## Context

A conversation can move while its terminal and preview keep running. The
terminal host still needs the original launch directory to manage the process.
The saved session inventory can lag behind the live session.

## Decision

Resolve the title, worktree label, Git monitoring and preview target from the
identified session's live directory, then its saved directory, falling back to
the terminal launch directory. Retain the last live directories through a failed
poll, but disable identity inference until the next successful poll.

Keep one preview per view. When the requested checkout changes, ask before
stopping the running preview. Wait for it to exit before opening the destination
review or editor.

## Consequences

A move takes effect on the next session update without restarting the terminal.
The original process keeps its working directory. Cancelling a preview switch
keeps that process running. A failed poll can delay discovery of another move.
