# Task 11 · Route shared attention decisions through the terminal host

- Feature `switch-window-focus`
- Criteria AC-15, AC-16, AC-17, AC-19, AC-20
- Dependencies `[3, 8, 10]`
- Status done

## Outcome

Integrate the shared attention queue with the host registry and exact input controller. Define a bounded host protocol to publish a view's current attention observation, select a reachable destination, revalidate its exact attention item and display, exclude failed targets for one request, record a visit after platform focus succeeds, and acknowledge the exact completed turn. Retain age, visits, and acknowledgements across swaps and temporarily detached views while their hosted sessions exist. Reuse the established destination snapshot. Leave input handlers, provider history lookups in the TUI, and platform focus calls to task 6.

Q11 remains deferred.

## Shared edit areas

Terminal host and remote terminal manager, with a small host submodule if useful. Coordinate any overlapping registry work with Task 4.

## Acceptance checks

Use multiple host command connections with three registered live views. Exercise mixed priority, global cycle after changing source, a fresh request in a visited session, a reviewed turn surviving an ownership change, view disconnect, stale selection, and skipping a failed focus without marking a visit. Ensure an unrelated or outdated view publication cannot overwrite a current controller's attention item.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-11` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-11`. Started at f0864ec6ba3427993c1d2f65e20f3bfe7cdb63ae. Landed 1009157659d45280acd79f374cd784d8100a0508 after all four attention host tests passed again on the verified tip.

### Attempt 1 implementation handoff

- Starting tip `f0864ec6ba3427993c1d2f65e20f3bfe7cdb63ae` verified on `based-task/switch-window-focus/task-11`. Integration target `switch-window-focus`. The new commands use unreleased protocol 5.
- Use `Manager::publish_attention(terminal, &key, observation)` for the registered display that currently controls the exact hosted conversation. Pass `None` to clear an actionable item when the same controller still displays that session. Hiding the display or losing control leaves the hosted item's history intact. Cache successful publications by display, exact key and `Manager::attention_control` to avoid repeat IPC. Send again when the item, display, or input owner changes. A false result means the host could no longer confirm the display, controller, conversation, or supplied hosted waiting occurrence.
- `AttentionObservation` holds the stable `AttentionItem`, an optional `first_observed_ns` on local `CLOCK_MONOTONIC`, and an optional `hosted_waiting_sequence`. Include the sequence for a hosted lifecycle item and key its ID by the terminal and sequence within the exact conversation. The host verifies that sequence against current PTY evidence and uses its observed timestamp. Native waiting IDs and completed turn IDs can supply their timestamp without a hosted sequence.
- Use `select_attention(&excluded)` to get an `AttentionDestination` with the exact `target` and standard `destination`. Call `revalidate_attention(&selection)` in the focus callback before dispatch. Use `finish_attention(&selection, focused)` once after the attempt. It returns true when it recorded the visit after successful focus. A failed or stale attempt can be retried with that exact target in the exclusions for the same explicit action. Exclusions are bounded by `MAX_ATTENTION_EXCLUSIONS`. One pending ticket per command connection is retained until the next selection, finish or disconnect. Selection and result commands leave the terminal attachment unchanged.
- Use `acknowledge_attention(terminal, &key, turn_id)` before selecting for Done & next. Acknowledgement requires the exact latest published completed ID and the current display/controller for that session. Publish newly discovered completion evidence first where applicable. Repeating the same completion after a controller change preserves its acknowledgement.
- `env -u TRACR_DEV_CONTROL TMPDIR="$PWD/.tmp" GIT_CEILING_DIRECTORIES="$PWD/.tmp" cargo test --locked --offline --target-dir .tmp/task-11-target --jobs 4 --lib --quiet` passed 354 library tests with 4 ignored. Three independent command connections exercised priority and age, a shared visit cycle, fresh items, acknowledgement across controller transfer, detached and disconnected views, stale targets and publications, failed focus and request bounds. A PTY fixture verified waiting-occurrence revalidation and pruning on exit.
- Clippy on the library passed with two existing rendering warnings and the manager APIs awaiting Task 6 callers. Rustfmt on changed Rust files and `git diff --check` passed.
