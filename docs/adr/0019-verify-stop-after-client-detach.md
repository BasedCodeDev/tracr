# Verify Stop after client detach

## Context

With Codex 0.177.4 a successful unsubscribe can leave a runtime and writer
alive while a client is attached. Spawned agents can keep both after their
parent closes. A live move can also leave an older folder in Activity and
in a process's working directory.

## Decision

Extend ADR 0011 with one bounded operation per explicit Stop. Establish the
family and terminal impact before acting. A newly selected row may adopt
a moved folder only when the live and saved records agree on the same
conversation, location and ancestry. Pin the reviewed location thereafter.

Check for active work and ownership changes before disconnecting clients.
Verify terminal exit before spending the release attempt. For a verified
idle target retained by the daemon, record recovery information before a
targeted archive and immediate restore. Check runtime membership and writer
release independently. Report each member's outcome and require a fresh
user action for another attempt.

Review a shared daemon restart separately with its full impact. For moves,
review blocking work and client exits separately from the saved directory
change. Revalidate the move after Stop. A process directory alone cannot
authorize termination.

## Consequences

Stop can finish while another session continues working. Ambiguous ownership
or changed work can still block it. An interruption between archive and
restore requires recovery. Moving a conversation can leave processes in the
old directory, so worktree cleanup needs independent checks.
