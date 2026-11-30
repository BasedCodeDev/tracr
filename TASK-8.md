# Task 8 · Select and acknowledge shared attention items

- Feature `switch-window-focus`
- Criteria AC-16, AC-17, AC-19, AC-20
- Dependencies `[1]`
- Status in progress

## Outcome

Implement the shared selection policy as a host-owned data structure ready for task 6 to wire into navigation. Consume currently reachable candidates with exact session and attention-item identity, priority, and time first waiting. Rank waiting approvals and input ahead of completed turns, then oldest first. Use deterministic ties. Skip the current view and allow the caller to exclude failed or stale candidates for a single request. Track successful visits across the cycle and shared acknowledgements of completed turns. New requests can re-enter immediately for a previously visited session. Keep storage bounded to live session state and keep policy independent of compositor, IPC and TUI types. Record the internal API and assumptions for task 6.

Q11 remains deferred.

## Shared edit areas

New attention selection module and its library module declaration. Coordinate the module declaration with task 2.

## Acceptance checks

Exercise three candidates across different sources with mixed priorities, deterministic cycling, and exhaustion. Check fresh requests from an already visited session, global acknowledgement of a specific completed turn, replacement by a newer turn, current view, and stale or failed destinations. Verify that task 6 can mark a visit only after focus succeeds.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-8` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-8`. Verify the starting tip from the coordinator record. Checks and landing pending.
