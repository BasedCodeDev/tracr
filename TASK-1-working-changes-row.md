# Task 1 — Add selectable working-changes nodes for dirty checkouts

- Feature: working-changes
- Criteria: AC1, AC2 (selection and layout), AC3, AC5 (graph and navigation), AC7 (node lifecycle and selection)
- Dependencies: 2
- Status: done

Reopened after review. Replace the former single row with one connected hollow node per dirty checkout in the displayed repository. Use the worktree inventory and status keyed by checkout path. Insert each node above its own loaded HEAD, including linked and detached checkouts whose HEAD is older than the browsed checkout's HEAD. Show distinct labeled nodes for dirty checkouts that share a HEAD. Clean, bare, and unborn checkouts have no node. Integrate each node with existing graph lanes and keep navigation and hit testing usable for surrounding commit and session rows.

Preserve keyboard and click selection across layout changes and refreshes by checkout path. When the selected checkout becomes clean, select its current HEAD. Use the new HEAD after a commit, even if status and HEAD updates arrive separately. Discarding changes selects the existing HEAD. Keep `f` following the browsed checkout's commit, and keep the browsed folder when inspecting another checkout's node. Commit and session actions retain their usual targets.

Keep the `selected_working_changes(browser, view) -> Option<PathBuf>` entry point for task 3. Return the selected node's checkout in either layout, using the existing Git visibility and stale-preview guards. Task 3 owns file details and their through-UI acceptance.

Verify a dirty sibling at an older commit while browsing main, dirty worktrees sharing HEAD, no nodes for clean and unborn checkouts, keyboard and mouse selection, zoom persistence, and selection after both commit and discard. Run the focused graph, rendering, and TUI tests. Keep the Git lifecycle fixture's clean HEAD navigation assertions aligned with the revised row rules.

## Revised attempt

- Branch: `based-task/working-changes/task-1-r2`
- Worktree: `/home/seb/Work/Based.Tracr/.worktrees/working-changes-task-1-r2`
- Landed: `5ea87bbc139df03b70f68d0e9a3df0dd938f42f2`. Coordinator verified the rebased Rust Git, worktree status, and graph render groups, formatting, build, and the Working changes, Git lifecycle, and Git sessions PTY checks. The final fixture-only repair passed an independent rerun.
- Added labeled hollow spurs connected to checkout HEAD in the displayed repository. Selection uses checkout path. The status monitor captures the current HEAD on a dirty-to-clean transition so it can select the new commit when the refreshed graph arrives.
- `cargo test --locked --offline --lib git_` passed 81 tests with one manual case ignored. `cargo test --locked --offline --lib worktree_status` passed two tests. `cargo test --locked --offline --test git_render` passed 11 tests with one manual case ignored.
- `cargo fmt --all -- --check`, `cargo clippy --locked --offline --all-targets -- -D warnings`, `cargo build --locked --offline`, and `git diff --check` passed.
- `working_changes_check.py`, `git_lifecycle_check.py`, and `git_sessions_check.py` passed with a task-built binary, local PTY and socket access, and checkout-local fixtures. The Working changes fixture selects checkout labels explicitly at a shared HEAD and verifies that committing removes the main node and selects the new commit.
- Reproduced the coordinator's Git sessions timing failure against the same binary in three of four runs. After reopening the drawer, the fixture now waits for the rendered selected commit before testing Actions and retries Home while the graph is settling. It still verifies the different commit and session action routes. All four reruns passed, and an instrumented fifth run observed an initial Home that did not move selection before the retry succeeded.

## Original attempt

- Branch: `based-task/working-changes/task-1`
- Worktree: `/home/seb/Work/Based.Tracr/.worktrees/working-changes-task-1`
- `cargo test --offline --lib git_sessions::tests` passed all 7 tests.
- `cargo test --offline --lib tui::cleanup_tests::git_` passed all 19 tests, including keyboard and mouse selection in both layouts, zoom persistence, detached checkout selection, and unborn checkout omission.
- `cargo test --offline --lib git_` passed 80 tests with one manual performance test ignored. The checkout-local `TMPDIR` was also set as `GIT_CEILING_DIRECTORIES` so Git discovery fixtures with no repository remained outside the enclosing checkout's repository scope.
- `cargo fmt --all -- --check` and `git diff --check` passed.
- Landed: `a7315b4e3bbe1a0546673f9a39f1089be974e1db`. Coordinator rechecked the integrated diff and reran the Git test group (80 passed, one ignored).
