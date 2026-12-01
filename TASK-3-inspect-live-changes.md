# Task 3 — Inspect live file changes in zoom

- Feature: working-changes
- Criteria: AC2, AC3, AC4, AC6, AC7, AC8
- Dependencies: 1, 2
- Status: done

Show the working-changes details in the zoomed Git right pane while the checkout-keyed row is selected. Integrate keyboard and mouse focus, group file entries, and open a scrollable file diff in place. Escape restores the list selection. Provide loading, clean and error states. Read on opening and on invalidation, refresh an open diff, return to the list when its entry disappears, and discard superseded results. Restore the usual commit tabs when returning to a commit selection. Keep graph navigation responsive.

The checkout revision is available through `Browser::worktree_status_revision(&self, root: &Path) -> u64`. A completed read with identical counts advances this revision without marking the global views dirty. Check the open pane's revision and task readiness in the idle activity condition so it updates while no input is arriving. Identify a file selection by group and path and use the latest corresponding entry when loading its diff.

Run focused TUI and backend tests. Use a terminal acceptance fixture for the normal entry point, selection and zoom, partially staged and untracked files, live content edits with unchanged counts, stage and commit transitions, and checkout isolation.

## Attempts

- Branch: `based-task/working-changes/task-3`
- Worktree: `/home/seb/Work/Based.Tracr/.worktrees/working-changes-task-3`

Coordinator verified and landed `4e19d4671891ad38bbfe0b80e3b85503f141b454` after rebase. Format, focused Rust tests, build, Working changes PTY, and Git sessions PTY passed on the rebased tip.

- Added a checkout-keyed pane with cancellable status and diff reads, file grouping, list and patch scrolling, and split keyboard and mouse focus. Returning to a commit restores the selected commit tab.
- `cargo fmt --all -- --check` and `cargo clippy --offline --locked --all-targets -- -D warnings` passed.
- `cargo test --offline --locked --lib git_` passed 80 tests with one manual test ignored. `cargo test --offline --locked --lib working_changes` passed all three tests. `cargo test --offline --locked --test git_render` passed ten tests with one manual case ignored.
- The new Working changes PTY fixture passed both staged and unstaged patches, twice-refreshed contents with unchanged counts, stage and commit to clean transitions, and detached-checkout isolation with click-to-open. The Git sessions and stash-history PTY regressions passed.
