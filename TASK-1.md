# Task 1 · Register live Tracr views and resolve session destinations

- Feature `switch-window-focus`
- Criteria AC-02, AC-03, AC-05, AC-07
- Dependencies `[]`
- Status in progress

## Outcome

Build the terminal-host contract for registration, active display updates, destination lookup and revalidation. Give each connected TUI client a distinct identity and keep live display state separate from remembered views and controller state. Report only registrations actually displaying and controlling the exact hosted session. Dispose of registrations on disconnect. Handle an open racing with a concurrent launch without accidentally taking control. Preserve existing protocol upgrade and recoverable host-disconnect behavior. Use an opaque, bounded, versioned platform registration payload so task 2 owns environment interpretation. Document the contract for task 3.

Q11 remains deferred.

## Shared edit areas

Host dispatch, wire and shared terminal manager.

## Acceptance checks

Exercise two connections, current controller elsewhere, view switched, same requester, disconnect and stale lookup. Exercise a concurrent launch outcome and verify lookup does not modify input or display size.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-1` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-1`. Verify the starting tip from the coordinator record. Checks and landing pending.
