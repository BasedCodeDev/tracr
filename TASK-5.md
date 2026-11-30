# Task 5 · Transfer active Attention reviews and preview processes

- Feature `switch-window-focus`
- Criteria AC-09, AC-12, AC-14
- Dependencies `[4, 9]`
- Status in progress

## Outcome

Transfer per-session active Attention review state and preview controls to the receiving view, including when both sessions are in review. Use task 9's execution handle in the shared host for running previews so a swap never restarts the process and existing output and controls remain available. Preserve existing preview safety and cleanup for normal stop, review exit, and stopped sessions.

Q11 remains deferred.

## Shared edit areas

Checkout preview and Attention controller, terminal host and swap notification application.

## Acceptance checks

Exercise review before preview, while preview is running, and both views reviewing. Verify unchanged process identity and output continuation, and stop the preview from the receiving view.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-5` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-5`. Verify the starting tip from the coordinator record. Checks and landing pending.
