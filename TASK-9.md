# Task 9 · Separate preview execution from its originating view

- Feature `switch-window-focus`
- Criteria AC-14
- Dependencies `[]`
- Status in progress

## Outcome

Extract the existing approved preview execution into an internally reusable process handle that the terminal host can own per session in task 5. Keep the current UI on the same execution path while this task lands independently. Carry launch-time checkout identity validation, process group cleanup and reaping, and bounded captured output into the handle. Provide a transferable recipe for a host RPC, an output/status snapshot, stop, and completion observation. Allow multiple controllers to read one execution over time without replacing the process. Keep approval and configuration editing in the existing view logic, and do not change swap or Attention routing in this task.

Q11 remains deferred.

## Shared edit areas

Checkout preview process worker and preview controller's local execution use. Task 5 integrates the terminal-host protocol and per-session review ownership.

## Acceptance checks

Existing preview controller tests and isolated synthetic checkout preview flow still pass. A focused execution test verifies that one child emits output read through successive observers and is stopped and reaped using the same execution handle.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-9` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-9`. Verify the starting tip from the coordinator record. Checks and landing pending.
