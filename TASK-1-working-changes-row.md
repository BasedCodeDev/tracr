# Task 1 — Select Working changes in the graph

- Feature: working-changes
- Criteria: AC1, AC2 (selection and layout), AC3 (row availability), AC5
- Dependencies: None
- Status: done

Add one checkout-keyed selection immediately above the selected checkout's HEAD. Use the existing displayed checkout context, including folders inside a checkout, linked worktrees and detached HEAD. Keep the row for clean checkouts with a commit and omit it when there is no HEAD commit. Keyboard navigation and mouse selection must work in both layouts, and changing layouts must preserve selection. Keep follow-HEAD behavior and normal commit and session actions. Commit commands must never act on the working-changes row's anchor.

Expose a crate-level TUI helper `selected_working_changes(browser: &Browser, view: &View) -> Option<PathBuf>` within `tui.rs` for task 3. Return the path in both layouts when the row is the active Git selection, and respect the existing Git visibility and stale-preview guards. Task 3 owns the right pane.

Verify keyboard and mouse paths, zoom persistence, checkout switching, unborn checkout omission, and a detached or linked checkout sharing HEAD. Run focused `git_sessions` and relevant TUI unit tests.

## Attempts

- Branch: `based-task/working-changes/task-1`
- Worktree: `/home/seb/Work/Based.Tracr/.worktrees/working-changes-task-1`
- `cargo test --offline --lib git_sessions::tests` passed all 7 tests.
- `cargo test --offline --lib tui::cleanup_tests::git_` passed all 19 tests, including keyboard and mouse selection in both layouts, zoom persistence, detached checkout selection, and unborn checkout omission.
- `cargo test --offline --lib git_` passed 80 tests with one manual performance test ignored. The checkout-local `TMPDIR` was also set as `GIT_CEILING_DIRECTORIES` so Git discovery fixtures with no repository remained outside the enclosing checkout's repository scope.
- `cargo fmt --all -- --check` and `git diff --check` passed.
- Landed: `a7315b4e3bbe1a0546673f9a39f1089be974e1db`. Coordinator rechecked the integrated diff and reran the Git test group (80 passed, one ignored).
