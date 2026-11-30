# Task 3 · Route session activation and expose read-only viewing

- Feature `switch-window-focus`
- Criteria AC-01, AC-02, AC-03, AC-04, AC-05, AC-07, AC-10
- Dependencies `[1, 2]`
- Status in progress

## Outcome

Wire all normal session activation paths through the shared host and platform navigation contracts. Publish meaningful visible-session state and handle current, stale, unreachable and external sessions per spec. Preserve local preview activation and source browser state. Add Move to and Spectate here actions, and View here on a failed direct jump. Spectators can read, scroll and copy without taking control on Enter. Expose an action entry point for task 4's Swap Here.

Q11 remains deferred.

## Shared edit areas

TUI navigation, bindings and mouse, host attachment protocol and manager.

## Acceptance checks

Exercise keyboard and mouse routes from folders, sessions, worktrees, search and picker, automatic sole-session open, and F5. Use two views to confirm focus-only success retains ownership and a failed jump can offer a read-only view.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-3` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-3`. Verify the starting tip from the coordinator record. Checks and landing pending.
