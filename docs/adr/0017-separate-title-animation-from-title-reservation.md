# Keep window title reservations stable during activity updates

## Context

Tracr reserves distinct window titles on Linux. Reserving a title can involve a compositor query and a file lock. A running session changes its spinner ten times per second, including while its window is unfocused.

## Decision

Reserve the branch, project and session title together. Add the activity prefix only when writing the terminal title. Advance the title spinner between UI draws using the event loop's wait deadline.

Use the same session status and unseen completion rules for title and row indicators. Each visible row represents its own session. The title follows only the active terminal.

## Consequences

Window suffixes stay stable across status changes. Spinner updates need no new reservation or full UI redraw. Row spinners share a separate clock so hiding the lists can stop their redraws while the title keeps moving.
