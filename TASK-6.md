# Task 6 · Route Next attention through the shared destination registry

- Feature `switch-window-focus`
- Criteria AC-15, AC-16, AC-17, AC-18, AC-19, AC-20
- Dependencies `[3, 5]`
- Status blocked

## Outcome

Replace local auto-advance with explicit shared navigation for Next attention and Done & next. Track eligible attention items, visit cycle, and reviewed turns across views by stable session and event identity. Preserve urgency and oldest-first within priority, allow new requests immediately, include ordinary folders, skip stale and detached items, keep F5 local, and never launch a preview solely by focusing attention. Preserve existing terminal handling and review operations.

Q11 remains deferred.

## Shared edit areas

Attention controller and TUI routing, shared host records.

## Acceptance checks

Exercise three controllers, mixed priorities, newly arrived request, marked reviewed across swap, and stale or failed destination. Verify no focus change after a reply or readiness event without an explicit command.

## Progress and attempts

No attempts recorded. Record each attempt's branch, worktree, starting tip, check results, and landed commit here.
