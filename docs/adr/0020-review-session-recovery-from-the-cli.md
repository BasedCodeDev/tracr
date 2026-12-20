# Review session recovery from the CLI

## Context

A pending family relink can block a move in another project. During worktree
closeout an agent needs to identify the blocker and distinguish an unapplied
move from a missing acknowledgement. An earlier client could leave a side
chat at the destination with a pending resume and an unloaded parent.

## Decision

Expose pending session operations by ID. Keep the family responsible for
its nested journals. Use the workspace's recovery review and execution logic
under the relocation lock. Recompute a change token from the recorded operation
and reviewed effects before resuming. Require separate confirmation for
interruptions and retaining read-only settings. Verify an already relocated
child in place, including its native settings when loaded.

Bundle instructions with the binary so agents can follow this protocol.
Installers use the verified executable to manage the skill. Preserve local
changes and allow installation to be skipped.

## Consequences

Recovery can finish a recorded move without restarting a completed live
update or reopening a nested parent. Journal conflicts, missing sources and
unverified updates remain visible. A review token detects changes. The operator
still decides whether another project's work is in scope. Closeout needs
independent saved-session and writer checks after a successful recovery.
