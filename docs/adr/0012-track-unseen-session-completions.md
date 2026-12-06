# Track unseen session completions across views

## Context

A session can finish a turn while another terminal or a Workspace panel has focus. Multiple Tracr windows can observe the same turn.

## Decision

Track completion separately from runtime status. Store unseen completions by provider, source and native session ID in a shared SQLite database. Associate observations with turn generations so a delayed idle report cannot restore an acknowledged result.

## Consequences

A foreground view can acknowledge a result for all windows, and pending review survives restarts. Operations that require an idle session still use its provider runtime status.
