# Task 5 — Repair terminal session fixtures

- Feature: working-changes
- Criteria: full integrated verifier
- Dependencies: None
- Status: done

Diagnose and fix inline_check.py and terminal_share_check.py, preserving resize, ownership, sharing and release assertions. Fix product behavior only if evidence establishes a defect. Run both PTY fixtures.

## Attempts

- Branch: `based-task/working-changes/task-5`
- Worktree: `/home/seb/Work/Based.Tracr/.worktrees/working-changes-task-5`

Coordinator verified and landed `c806047dd859509729ba4cb41f9abfba49543858`. Inline and terminal sharing PTY checks passed after rebase.
- Inline resize assertions keep checking both PTY dimensions and account for Tracr's single-row control footer.
- The fake title fixture supplies consistent configured names and previews in state DB inventory and thread reads. This keeps an inventory refresh after one session exits from assigning the default fixture title to the other session.
- `python3 tests/fixtures/app-server/inline_check.py ../working-changes/target/debug/tracr` passed.
- `python3 tests/fixtures/app-server/terminal_share_check.py ../working-changes/target/debug/tracr` passed.
- Both checks used local Unix sockets and checkout-local scratch with `GIT_CEILING_DIRECTORIES` set.
