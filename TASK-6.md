# Task 6 · Route Next attention through the shared destination registry

- Feature `switch-window-focus`
- Criteria AC-15, AC-16, AC-17, AC-18, AC-19, AC-20
- Dependencies `[3, 4, 8, 10, 11]`
- Status done

## Outcome

Replace local auto-advance with explicit shared navigation for Next attention and Done & next. Use task 10's waiting-request evidence and task 11's shared host routing protocol. Publish eligible attention items with stable session and event identity, include ordinary folders, skip stale and detached items, keep F5 local, and never launch a preview solely by focusing attention. Preserve existing terminal handling and review operations.

Q11 remains deferred.

## Shared edit areas

Attention controller and TUI routing, shared host records. Coordinate with task 5 on the view's focused review and exact completed-turn state. Task 7 verifies these parallel changes together.

## Acceptance checks

Exercise three controllers, mixed priorities, newly arrived request, marked reviewed across swap, and stale or failed destination. Verify no focus change after a reply or readiness event without an explicit command.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-6` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-6`. Verify the starting tip from the coordinator record. Checks and landing pending.


### Attempt 1 implementation handoff

- Verified starting tip `ed4811aa789f3c08dfc01f5b9e0618345311a74a` on `based-task/switch-window-focus/task-6`. Integration target `switch-window-focus`.
- The TUI publishes its currently displayed, controlled conversation with the exact hosted key and control token. Successful publications are cached. Hosted waiting sequences and verified native call IDs identify new requests. Flag-only observations retain their identity across controller changes until a transition clears eligibility.
- Alt+~ and the Actions entry share the destination adapter with Move to. The host ranks candidates and records visits after validated focus. Failed or stale targets are skipped during that request. F7 and the Done & next button acknowledge the stored completed turn before routing. F5 still starts local review. Replies and fresh readiness leave focus in the same view.
- `env -u TRACR_DEV_CONTROL TMPDIR="$PWD/.tmp" GIT_CEILING_DIRECTORIES="$PWD/.tmp" cargo test --locked --offline --target-dir .tmp/task-6-target --jobs 4 --lib --test browsing --test search --test live_status --quiet` passed 356 library, 44 browsing, 3 search, and 7 live-status tests, with five ignored. The three-controller fixture used real host commands and PTY activity with a controlled platform focus callback. It covered priority, a shared visit cycle, a failed focus, hosted and native same-kind replacement, stale validation, and review acknowledgement across a swap.
- `attention_legacy_check.py`, `checkout_preview_check.py`, and `drawer_check.py` passed against the Task 6 binary. They covered explicit F5, no focus change on reply or readiness, no preview on Next attention, and the shortcut and Actions entry from browser and review surfaces.
- Clippy passed with two pre-existing Git list rendering warnings. Rustfmt on the changed Rust files and `git diff --check` passed. Live Hyprland and Herdr focus verification remains in Task 7.
- Landed d33409f61833ffe336f452e2e5a9e0edf3f778e8 after rebasing onto the repaired startup registration. The 357 library, 44 browsing, 3 search, and 7 live-status tests passed again with 5 ignored. Two live Hyprland trials used Alt+~ in a disposable Tracr browser to jump to a waiting session on another workspace, then confirmed Wayland input reached that existing terminal.
