# Task 3 — Inspect the selected checkout's live file list

- Feature: working-changes
- Criteria: AC2, AC4, AC5 (checkout isolation), AC6, AC7 (live lists), AC8
- Dependencies: 1, 2
- Status: in progress

Reopened after review. In normal Git, route `i` on a working-changes node to a read-only file-list dialog. In zoomed Git, selecting the node retargets the existing right pane and `i` focuses it. Identify the checkout from the selected node even when the browsed folder belongs to another worktree. Group staged, unstaged, and untracked files, retaining both entries when one path is partially staged. Use the existing commit details when selection returns to a commit.

Reuse task 2's checkout reads and revision invalidation for loading, live updates, manual refresh, and read errors. Discard superseded results from another node or file. The normal dialog is file-list only. Use regression checks for the existing zoomed file diff and Escape behavior.

Update the Working changes PTY fixture to browse main and inspect dirty sibling nodes at their own HEADs, including siblings that share a commit. Exercise keyboard and mouse selection, the normal-view file list, zoom and focus, partially staged and untracked files, edits with unchanged counts, staging, a commit and clean transition, and stale result and read error handling. Run the focused TUI, backend and PTY checks.

## Revised attempt

- Branch: `based-task/working-changes/task-3-r2`
- Worktree: `/home/seb/Work/Based.Tracr/.worktrees/working-changes-task-3-r2`

## Original attempt

- Branch: `based-task/working-changes/task-3`
- Worktree: `/home/seb/Work/Based.Tracr/.worktrees/working-changes-task-3`

Coordinator verified and landed `4e19d4671891ad38bbfe0b80e3b85503f141b454` after rebase. Format, focused Rust tests, build, Working changes PTY, and Git sessions PTY passed on the rebased tip.

- Added a checkout-keyed pane with cancellable status and diff reads, file grouping, list and patch scrolling, and split keyboard and mouse focus. Returning to a commit restores the selected commit tab.
- `cargo fmt --all -- --check` and `cargo clippy --offline --locked --all-targets -- -D warnings` passed.
- `cargo test --offline --locked --lib git_` passed 80 tests with one manual test ignored. `cargo test --offline --locked --lib working_changes` passed all three tests. `cargo test --offline --locked --test git_render` passed ten tests with one manual case ignored.
- The new Working changes PTY fixture passed both staged and unstaged patches, twice-refreshed contents with unchanged counts, stage and commit to clean transitions, and detached-checkout isolation with click-to-open. The Git sessions and stash-history PTY regressions passed.
