# Task 4 — Repair worktree launch fixtures

- Feature: working-changes
- Criteria: full integrated verifier
- Dependencies: None
- Status: in progress

Git lifecycle, worktree overlay, and worktree discard checks reproduce on main. Diagnose and fix the disposable fixture setup, including fake daemon readiness and isolation of temporary checkouts where needed. Preserve the assertions that exercise actual launch, lifecycle and discard behavior. Run git_lifecycle_check.py, worktree_overlay_check.py and worktree_discard_check.py.

## Attempts

- Branch: `based-task/working-changes/task-4`
- Worktree: `/home/seb/Work/Based.Tracr/.worktrees/working-changes-task-4`
