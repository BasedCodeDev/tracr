# Task 4 — Repair worktree launch fixtures

- Feature: working-changes
- Criteria: full integrated verifier
- Dependencies: None
- Status: done

Git lifecycle, worktree overlay, and worktree discard checks reproduce on main. Diagnose and fix the disposable fixture setup, including fake daemon readiness and isolation of temporary checkouts where needed. Preserve the assertions that exercise actual launch, lifecycle and discard behavior. Run git_lifecycle_check.py, worktree_overlay_check.py and worktree_discard_check.py.

## Attempts

- Branch: `based-task/working-changes/task-4`
- Worktree: `/home/seb/Work/Based.Tracr/.worktrees/working-changes-task-4`

Coordinator verified and landed `ac24d54f55ae85289f79a76e3c5968b604087b38`. Git lifecycle, worktree overlay and worktree discard PTY checks passed after rebase.

The fake Codex daemon now answers the readiness probe in the linked-worktree launch fixtures. The overlay asserts the child PTY content size after Tracr reserves its footer. Git lifecycle derives its history boundary from the actual startup request and keeps the original discovery job blocked during a separate launch probe. Archive recovery sets a Git ceiling around its intentionally non-repository fixture.

Validation with the feature binary and fixture-local TMPDIR and Git ceiling:

- `python3 tests/fixtures/app-server/git_lifecycle_check.py "$binary"` passed all lifecycle scenarios.
- `python3 tests/fixtures/app-server/worktree_overlay_check.py "$binary"` passed.
- `python3 tests/fixtures/app-server/worktree_discard_check.py "$binary"` passed.
- `git diff --check` and Python AST parsing passed.
