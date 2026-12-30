# Share background observation across Linux windows

## Context

Each Tracr window polled the same Codex sources, read transcript history and watched
many of the same checkouts. Opening more windows multiplied these costs. Existing
terminal hosts can outlive a client upgrade.

## Decision

Use advisory locks in a private Linux runtime directory to elect one window for
each matching observation. Owners publish bounded, timestamped snapshots by
atomic replacement. Capture coordinates writers per state directory and session.
Windows with identical worktree inventories share status monitoring. Keep focus,
selection and interactive operations local. This lets windows cooperate without
changing the terminal host protocol.

Filter Linux file-open events at registration through a local patch to notify.
Both consumers discard these events and processing them wakes every subscriber.

## Consequences

A follower can take over when an owner exits. Followers can briefly show older
data. Invalid or stale snapshots allow local work, as do unsupported platforms
and unavailable private storage. Partially overlapping inventories may still
duplicate watches. Keep the Linux event mask and read-only regression test in
review when updating notify.

See [performance measurements and ownership rules](../multi-client-performance.md).
