# Task 2 — Read checkout file changes and diffs

- Feature: working-changes
- Criteria: AC4, AC7 (status invalidation), AC8 (read errors)
- Dependencies: None
- Status: done

Provide asynchronous read-only Git status and per-file diff operations, including literal and non-UTF-8 paths, staged and unstaged entries for one file, untracked additions, and binary output. Keep Git external diff and text conversion disabled. Reuse existing safe Git process handling. Preserve current dirty counts and expose refreshed checkout revisions to the UI even when counts are identical.

Expose `crate::working_changes::read(&Path) -> Result<Vec<Entry>, String>` and `crate::working_changes::diff(&Path, &Entry) -> Result<String, String>`. Entry is cloneable and equatable and exposes a Git-relative `PathBuf` and `Group` (`Staged`, `Unstaged`, `Untracked`), plus any rename information the backend needs. Expose the last completed status invalidation revision per checkout from the existing status monitor for use by task 3, including manual refresh through the existing Git generation. The right pane owns request identity and presentation.

Run focused working_changes and worktree_status unit tests. Verify partially staged changes, ignored and untracked files, binary and literal path handling, and revision updates without changed counts.

## Attempts

- Branch: `based-task/working-changes/task-2`
- Worktree: `/home/seb/Work/Based.Tracr/.worktrees/working-changes-task-2`

Coordinator verified and landed `fd5490c1f17115e870b85a2617a31b27bc255f9a` after rebase. Three working-changes and two worktree-status tests passed.
- Checks passed: cargo test --offline --locked --lib working_changes (2 tests) and cargo test --offline --locked --lib worktree_status (2 tests). Test fixtures and build outputs used task-local scratch.
- Verified separate staged and unstaged patches, renames, ignored and untracked files, binary content, literal and non-UTF-8 filenames, missing-file errors, and bypass of external diff and text conversion drivers.
- Verified filesystem changes and manual Git-generation refresh advance the checkout revision even if status counts are identical.
