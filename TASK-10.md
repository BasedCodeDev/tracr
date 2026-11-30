# Task 10 · Preserve distinct attention requests in terminal and provider observations

- Feature `switch-window-focus`
- Criteria AC-16, AC-19
- Dependencies `[1]`
- Status in progress

## Outcome

Expose reliable identity and age evidence that the shared Attention router can use for a fresh waiting request. Record a new hosted waiting occurrence on a trusted lifecycle transition even if an intervening Working event was processed in the same PTY chunk before the next UI poll. Preserve native request identity from existing verified Codex observations where available. Keep an unchanged request stable across duplicate redraws, repeat polling, and controller changes. Bind evidence to the exact conversation rather than the terminal title or folder. Document provider coverage and the limit of flag-only status evidence. Leave routing, priority, and review acknowledgement to tasks 6 and 8.

Q11 remains deferred.

## Shared edit areas

Hosted activity parsing and catalog fields, Codex request observation, browser runtime status plumbing where needed. Coordinate shared terminal-host and manager edits with task 3 and task 4.

## Acceptance checks

A hosted fixture observes two same-kind waiting requests separated by Working in one PTY burst, preserves identity on duplicate events, and clears the observation when the conversation changes. A native history fixture distinguishes consecutive verified input requests with the same status flags. The queue can use stable event identity and first-observed time across view switches.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-10` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-10`. Verify the starting tip from the coordinator record. Checks and landing pending.
