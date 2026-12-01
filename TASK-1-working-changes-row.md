# Task 1 — Select Working changes in the graph

- Feature: working-changes
- Criteria: AC1, AC2 (selection and layout), AC3 (row availability), AC5
- Dependencies: None
- Status: in progress

Add one checkout-keyed selection immediately above the selected checkout's HEAD. Use the existing displayed checkout context, including folders inside a checkout, linked worktrees and detached HEAD. Keep the row for clean checkouts with a commit and omit it when there is no HEAD commit. Keyboard navigation and mouse selection must work in both layouts, and changing layouts must preserve selection. Keep follow-HEAD behavior and normal commit and session actions. Commit commands must never act on the working-changes row's anchor.

Expose a crate-level TUI helper `selected_working_changes(browser: &Browser, view: &View) -> Option<PathBuf>` within `tui.rs` for task 3. Return the path in both layouts when the row is the active Git selection, and respect the existing Git visibility and stale-preview guards. Task 3 owns the right pane.

Verify keyboard and mouse paths, zoom persistence, checkout switching, unborn checkout omission, and a detached or linked checkout sharing HEAD. Run focused `git_sessions` and relevant TUI unit tests.

## Attempts

- Branch: `based-task/working-changes/task-1`
- Worktree: `/home/seb/Work/Based.Tracr/.worktrees/working-changes-task-1`
