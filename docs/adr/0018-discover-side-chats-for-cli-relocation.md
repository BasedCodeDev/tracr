# Discover side chats for CLI relocation

## Context

Codex hides attached conversations from ordinary thread listings, even when
the caller specifies their IDs. A successful listing could therefore miss
a saved conversation in a checkout about to be removed.

## Decision

Share an extra discovery pass between CLI listing and move selection. Read
attachment IDs and parent IDs from each home's local index in read-only mode.
When that index lacks attachment data, use explicit attachment markers in
rollout metadata. Query Codex by parent in both archive partitions to obtain
the actual session summaries. Report incomplete discovery if an expected
attachment cannot be verified.

Use the existing workspace family relocation workflow for explicit CLI
family moves. Require interactive review when a child has active work.

## Consequences

CLI discovery makes additional requests per distinct parent. The interactive
browser keeps its existing startup path. Changes to the Codex index or rollout
format may require updates to the attachment reader. Callers can inspect the
family before moving it and verify every saved side chat after the move.
