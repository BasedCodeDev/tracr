# Task 6 — Repair relocation and creation fixtures

- Feature: working-changes
- Criteria: full integrated verifier
- Dependencies: None
- Status: done

Diagnose and fix release_check.py, session_release_check.py and worktree_create_check.py. Keep the relocation and worktree creation assertions meaningful. Fix product behavior only if evidence establishes a defect. Run all three fixtures.

## Attempts

- Branch: `based-task/working-changes/task-6`
- Worktree: `/home/seb/Work/Based.Tracr/.worktrees/working-changes-task-6`

Coordinator verified and landed `db43cdf8cabbe2561d8c8d381d8c8ecd6d628868`. Release, session release and worktree creation PTY checks passed after rebase.

- Reproduced the three baseline failures with the feature binary. The relocation modal wraps the full paths, the session list displays a status separator and ends with Create session, and an action menu can snapshot before Git ownership resolves.
- The fixes reconstruct the wrapped paths, select the intended session, allow the read-only turns listing, and retry opening the worktree form without repeating creation.
- Passed `release_check.py`, `session_release_check.py`, and `worktree_create_check.py` against the feature and main baseline binaries with checkout-local `TMPDIR`, matching `GIT_CEILING_DIRECTORIES`, and local Unix sockets.
