# Task 4 · Exchange live terminals and pending stop confirmations

- Feature `switch-window-focus`
- Criteria AC-04, AC-08, AC-09, AC-13
- Dependencies `[3]`
- Status in progress

## Outcome

Expose Swap Here after Move to. Transfer the hosted terminal session or exchange two sessions in the host as one conditional operation, including simultaneous competing requests, controller tokens and active-state changes. Publish resulting view changes to both TUIs. Preserve terminal state and carry the exact pending Stop session confirmation with its target through the swap. Leave an extension point for task 5's review transfer.

Q11 remains deferred.

## Shared edit areas

Terminal host, TUI actions and view state, session release.

## Acceptance checks

Two live terminals exchange control and rendered state; empty view receives a running terminal and former view returns to history. Test stale sessions/disconnect and contested transfers. Confirm Stop after swapping still targets only its originally reviewed session.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-4` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-4`. Verify the starting tip from the coordinator record. Checks and landing pending.
