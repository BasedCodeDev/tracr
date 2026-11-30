# Task 6 · Route Next attention through the shared destination registry

- Feature `switch-window-focus`
- Criteria AC-15, AC-16, AC-17, AC-18, AC-19, AC-20
- Dependencies `[3, 4, 8, 10, 11]`
- Status in progress

## Outcome

Replace local auto-advance with explicit shared navigation for Next attention and Done & next. Use task 10's waiting-request evidence and task 11's shared host routing protocol. Publish eligible attention items with stable session and event identity, include ordinary folders, skip stale and detached items, keep F5 local, and never launch a preview solely by focusing attention. Preserve existing terminal handling and review operations.

Q11 remains deferred.

## Shared edit areas

Attention controller and TUI routing, shared host records. Coordinate with task 5 on the view's focused review and exact completed-turn state. Task 7 verifies these parallel changes together.

## Acceptance checks

Exercise three controllers, mixed priorities, newly arrived request, marked reviewed across swap, and stale or failed destination. Verify no focus change after a reply or readiness event without an explicit command.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-6` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-6`. Verify the starting tip from the coordinator record. Checks and landing pending.
