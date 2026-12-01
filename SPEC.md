# Working changes in Git history

- Status: Verified and ready for closeout.
- Approval: The user approved this design and its acceptance criteria in the delivery conversation.
- Worktree: `.worktrees/working-changes`
- Feature branch: `working-changes`
- Local merge target: `main`

## User problem

The Git graph marks dirty checkouts, and Folders shows counts. The Git tab has no view of the current changed files or their contents.

## Agreed scope

Add a selectable, read-only **Working changes** row to the Git graph. In zoomed Git, the right pane follows the selected row and shows current working changes.

## Decisions

- **Q1, accepted default.** Show one row for the selected checkout, directly above its HEAD in the newest-first graph. Resolve the checkout from the browsed folder, including its subfolders. The row belongs to that checkout even if other branches have newer commits or another checkout shares the HEAD commit.
- **Q2, explicit clarification.** The row requires a checkout with a HEAD commit. An unborn repository has no row. An existing checkout with a HEAD commit keeps the row when clean, so it can confirm there are no changes.
- **Q3, accepted default.** The row is selectable in both the normal and zoomed Git panel. Pressing `z` with the row selected opens the working-changes details.
- **Q4, accepted default.** Show staged, unstaged, and untracked files and provide a diff for each. A file changed in both the index and the working tree appears in both applicable groups. Ignore files excluded by Git status.
- **Q5, accepted default.** Selecting a checkout or pressing `f` follows its HEAD commit. Up from that commit or a click selects Working changes. The row is a distinct selection keyed by checkout path. Preserve it across layout changes and updates within the same checkout. Commit actions require a commit selection.
- **Q6, accepted default.** Focus the right pane with the existing split controls. Enter or a click on a file opens its scrollable diff in that pane. Escape from the diff restores the file list and its selection.

## Data and refresh

- Read file status asynchronously from the checkout root. Use Git's staged comparison (HEAD to index) and unstaged comparison (index to working tree). Show untracked text files as additions and indicate when Git reports binary content. Keep paths literal, including filenames containing spaces or pathspec characters. Use read-only Git commands with external diff and text conversion disabled.
- Read fresh status when the right pane opens. Reuse worktree and Git metadata invalidation for as-you-work updates, and refresh on the existing manual refresh action. Invalidate on relevant events even when file counts are unchanged. Refresh a visible diff when its file changes, and return to the list if that entry disappears.
- Key requests and results by checkout and, for diffs, by status group and path. Discard results from superseded requests. Show loading, clean and read-error states. Keep status and diff reads independent of history refresh so the graph stays responsive.

## Acceptance criteria

- **AC1.** A user can select the Working changes row directly above the selected checkout's HEAD in either Git layout, using keyboard or mouse.
- **AC2.** With Git zoomed, selecting the row shows the selected checkout's current working changes on the right. Zooming from the selected row opens the same view. Selecting a commit again shows that commit's details.
- **AC3.** The row remains available when a checkout with a HEAD commit becomes clean, and its details show the clean state. An unborn checkout has no row.
- **AC4.** The file list reflects staged, unstaged, and untracked changes. A file with both staged and unstaged edits appears in both groups and exposes the corresponding diff from each entry.
- **AC5.** Checkout changes and `f` select HEAD. A linked or detached checkout displays its own files even when another checkout shares its commit. Normal commit and session rows keep their actions.
- **AC6.** Enter or a click opens the file diff on the right. Escape restores the file list at that file. The Git graph and Working changes selection remain visible.
- **AC7.** While inspecting changes, edit a file twice without changing the file counts, stage it, then commit it. The view reflects the changed diff, new group and clean state. A manual refresh also reloads the view.
- **AC8.** Rapid selection changes and checkout switches never display a stale result from another checkout or file. A status or diff read failure appears in the details pane and leaves Git navigation usable.

## Integrated verification

Reviewed feature tip `79e75df78143823545abdab7c7267de9426b7a0c` against local `main` at `ed7ac790d543fce3fdb902b36220904e24c19cf1`. The feature tree and index were clean. All three implementation tasks landed and their isolated worktrees and branches were removed.

- **AC1, AC2, AC3, AC5.** Graph and TUI tests verified keyboard and mouse selection, zoom persistence, no row for an unborn checkout, and HEAD following. The terminal fixture verified switching back to commit information, the clean state, and detached-checkout isolation.
- **AC4, AC6, AC7.** The backend tests verified actual staged and unstaged patches, literal and non-UTF-8 paths, rename, binary and untracked handling. The Working changes PTY test verified entering and leaving a patch and receiving edits, stage and commit transitions while the view stayed open.
- **AC8.** A disposable PTY run delayed one Git diff, then opened another. Only the newer diff rendered. An injected Git diff failure appeared in the pane, and commit navigation remained usable.
- **Passed.** Formatting, build, Clippy with warnings denied, full Rust suite, Python unit suite, Working changes PTY, Git sessions PTY, Git watch, stash history and worktree status. The complete verifier passed 35 of 43 stages.
- **Full verifier.** Eight stages failed on both the feature and the exact local main snapshot in this environment: Git lifecycle, inline terminal, terminal sharing, release, session release, worktree creation, worktree overlay and worktree discard. The feature had no additional failing stage. Git lifecycle and worktree overlay were independently reproduced on the baseline and timed out waiting for a fake worktree daemon. Fixing the wider terminal test suite is outside the approved feature.
- **Evidence.** The comparative runs used `./scripts/check.sh --offline` with local socket access. Logs and the delayed-diff check are in checkout-local `.tmp/based-code/`. Using the fixture temp directory as `GIT_CEILING_DIRECTORIES` prevented Git discovery from finding the enclosing repository in unrelated fixtures.

## Baseline repair

The user approved repairing the pre-existing checks before merge. The Working changes behavior and acceptance criteria are unchanged. Repair tasks retain the behavioral coverage of the failing fixtures and must pass locally before the full verifier is rerun.

## Final verification

Verified feature tip `49f628f` against local `main` at `ed7ac79`. The index was clean. The only unstaged change was an unrelated deletion of `todo.txt`, outside the verified changes. All six tasks landed and their task branches and worktrees were removed.

- `./scripts/check.sh --offline` passed all 43 stages, including the eight formerly failing fixtures and the dedicated Working changes acceptance test. The fixture repairs use disposable daemon readiness, current terminal dimensions, consistent mock titles and exact modal or graph assertions rather than relying on startup timing and unwrapped paths.
- `git diff --check` passed. The approved AC1–AC8 evidence above still applies because the repair commits changed only test fixtures and workflow documentation.
