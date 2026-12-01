# Task 3 — Inspect live file changes in zoom

- Feature: working-changes
- Criteria: AC2, AC3, AC4, AC6, AC7, AC8
- Dependencies: 1, 2
- Status: ready

Show the working-changes details in the zoomed Git right pane while the checkout-keyed row is selected. Integrate keyboard and mouse focus, group file entries, and open a scrollable file diff in place. Escape restores the list selection. Provide loading, clean and error states. Read on opening and on invalidation, refresh an open diff, return to the list when its entry disappears, and discard superseded results. Restore the usual commit tabs when returning to a commit selection. Keep graph navigation responsive.

Run focused TUI and backend tests. Use a terminal acceptance fixture for the normal entry point, selection and zoom, partially staged and untracked files, live content edits with unchanged counts, stage and commit transitions, and checkout isolation.

## Attempts
