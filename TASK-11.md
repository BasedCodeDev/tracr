# Task 11 · Route shared attention decisions through the terminal host

- Feature `switch-window-focus`
- Criteria AC-15, AC-16, AC-17, AC-19, AC-20
- Dependencies `[3, 8, 10]`
- Status in progress

## Outcome

Integrate the shared attention queue with the host registry and exact input controller. Define a bounded host protocol to publish a view's current attention observation, select a reachable destination, revalidate its exact attention item and display, exclude failed targets for one request, record a visit after platform focus succeeds, and acknowledge the exact completed turn. Retain age, visits, and acknowledgements across swaps and temporarily detached views while their hosted sessions exist. Reuse the established destination snapshot. Leave input handlers, provider history lookups in the TUI, and platform focus calls to task 6.

Q11 remains deferred.

## Shared edit areas

Terminal host and remote terminal manager, with a small host submodule if useful. Coordinate any overlapping registry work with Task 4.

## Acceptance checks

Use multiple host command connections with three registered live views. Exercise mixed priority, global cycle after changing source, a fresh request in a visited session, a reviewed turn surviving an ownership change, view disconnect, stale selection, and skipping a failed focus without marking a visit. Ensure an unrelated or outdated view publication cannot overwrite a current controller's attention item.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-11` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-11`. Verify the starting tip from the coordinator record. Checks and landing pending.
