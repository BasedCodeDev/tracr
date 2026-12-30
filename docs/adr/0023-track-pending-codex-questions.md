# Track pending Codex questions during active turns

## Context

Codex can keep working after it asks a question. The asynchronous tool
acknowledges delivery before the user answers. A long turn can also push the
request beyond the most recent MiB of session history.

## Decision

For a verified local writer, track accepted questions by call ID and
question index. Keep the request pending until all answers arrive or the
turn ends. A verified pending request takes precedence over Running, so
Waiting interrupts a checkout review as described in ADR 0021. Preserve
explicit approval, error and idle reports from the primary source.

On first observation, widen the history window until a turn boundary is
visible. Keep the turn state and last complete record offset in memory for
that writer and session. Resume there on append and rebuild after truncation
or file replacement. Discard the cursor when the writer disappears.

## Consequences

Tracr can restore Reviewing after an answer without relaunching the
preview. Startup may read more than one MiB for a long turn. Later polls
read new records and recheck the writer and file identity. Workspace
indicators that consume standalone updates must also consider pending
request evidence when the primary source reports Running.
