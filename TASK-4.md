# Task 4 · Exchange live terminals and pending stop confirmations

- Feature `switch-window-focus`
- Criteria AC-04, AC-08, AC-09, AC-13
- Dependencies `[3]`
- Status done

## Outcome

Expose Swap Here after Move to. Transfer the hosted terminal session or exchange two sessions in the host as one conditional operation, including simultaneous competing requests, controller tokens and active-state changes. Publish resulting view changes to both TUIs. Preserve terminal state and carry the exact pending Stop session confirmation with its target through the swap. Leave an extension point for task 5's review transfer.

Q11 remains deferred.

## Shared edit areas

Terminal host, TUI actions and view state, session release.

## Acceptance checks

Two live terminals exchange control and rendered state; empty view receives a running terminal and former view returns to history. Test stale sessions/disconnect and contested transfers. Confirm Stop after swapping still targets only its originally reviewed session.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-4` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-4`. Verify the starting tip from the coordinator record. Checks and landing pending.

- Verified starting tip `9eb67931648819c89ccf6d3164bb9e6ea2c93577` on the assigned branch. Integration target `switch-window-focus`.
- With `TRACR_DEV_CONTROL` unset and `TMPDIR` and `GIT_CEILING_DIRECTORIES` set to the task worktree's absolute `.tmp` path, `cargo test --locked --offline --target-dir .tmp/task-4-target --lib --test browsing --test search -- --test-threads=4 --quiet` passed 354 library, 44 browsing, and 3 search tests with 5 ignored.
- Four new tests used real command sockets, synthetic PTYs, and the rendered Actions picker. They covered empty-view receipt, return to history, two live sessions behind the picker and Stop modal, readable retained scrollback, input after exchange from a previously read-only attachment, lost registrations, stale source and destination revisions, stale frame and resize commands, and competing swap requests. The Stop fixture checked the exact transferred target, invoked the normal confirmation action, rejected a replacement PTY, and closed only the reviewed PTY. It used a synthetic provider target.
- `env -u TRACR_DEV_CONTROL cargo clippy --locked --offline --target-dir .tmp/task-4-target --lib --no-deps` passed with existing Attention queue and Git list warnings. Rustfmt on the six changed Rust files and `git diff --check` passed.
- Landed 46e97dedee365c7d62cf0b43a1902db1225cc550 after reconciling the new swap-aware registry with task 11. On that result 358 library, 44 browsing, and 3 search tests passed again, with 5 ignored.

## Handoff

- The Actions entry captures both published display revisions and the controller tokens. The host verifies both snapshots and changes both assignments in one request. Each view receives its swap through the existing display wake and poll path and acknowledges it when it publishes a frame under the new swap epoch. Old frames and stale Stop confirmation actions are rejected.
- `terminal_host::Host::swap` is the place to bind the transfer of session review ownership to the terminal exchange. `tui::session_navigation::apply_swap` is the place to restore review state after the manager adopts the incoming terminal. The event retains the outgoing terminal and exact conversation, as well as the incoming terminal metadata. Task 5 can replace the current exit of a legacy view-bound review there.
