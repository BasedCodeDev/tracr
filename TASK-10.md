# Task 10 · Preserve distinct attention requests in terminal and provider observations

- Feature `switch-window-focus`
- Criteria AC-16, AC-19
- Dependencies `[1]`
- Status done

## Outcome

Expose reliable identity and age evidence that the shared Attention router can use for a fresh waiting request. Record a new hosted waiting occurrence on a trusted lifecycle transition even if an intervening Working event was processed in the same PTY chunk before the next UI poll. Preserve native request identity from existing verified Codex observations where available. Keep an unchanged request stable across duplicate redraws, repeat polling, and controller changes. Bind evidence to the exact conversation rather than the terminal title or folder. Document provider coverage and the limit of flag-only status evidence. Leave routing, priority, and review acknowledgement to tasks 6 and 8.

Q11 remains deferred.

## Shared edit areas

Hosted activity parsing and catalog fields, Codex request observation, browser runtime status plumbing where needed. Coordinate shared terminal-host and manager edits with task 3 and task 4.

## Acceptance checks

A hosted fixture observes two same-kind waiting requests separated by Working in one PTY burst, preserves identity on duplicate events, and clears the observation when the conversation changes. A native history fixture distinguishes consecutive verified input requests with the same status flags. The queue can use stable event identity and first-observed time across view switches.

## Observation contract

- The protocol 5 host catalog exposes `Terminal::codex_waiting` while a hosted Codex terminal reports Waiting. Identify the item by the exact current `SessionKey`, terminal ID, and `HostedWaiting::sequence`. The launch key can be stale after a conversation switch. Use the current key from host destination validation.
- The host records the first report of each waiting occurrence in shared `CLOCK_MONOTONIC` nanoseconds. It processes each OSC report in order, including Working between same-kind Waiting reports in one read. Duplicate reports, input, and terminal resets or clear/redraw sequences preserve the occurrence. A conversation switch clears it. The host retains only the current occurrence and its terminal-local sequence.
- `Browser::standalone_waiting` exposes a pending `request_user_input` call ID from a matching lock-verified Codex rollout. The standalone poller retains its first-observed monotonic time while the call remains pending. A replacement ID reaches browser consumers even when its status flags are identical. The shared queue can retain the first observation for the exact session and call across independent discovery processes.
- The passive shared Codex app-server snapshot still supplies status flags. A sequence of identical Waiting samples without an observed lifecycle transition or verified call ID supplies no evidence of a new request. Exact approval IDs from the passive app-server and provider requests without a matching verified rollout remain outside this coverage. The observation paths retain IDs and timing without request or answer text.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-10` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-10`, starting from `bcd80224a393d38e8de7ae8f44253ea5255aff5f`. Landed 9e39629eafecb6665cef5da40d2a742d089e3594 after the rebased host occurrence check and all seven live-status tests passed.
- `cargo test --offline --locked --jobs 2 --lib --test live_status --quiet` passed 343 library tests and all 7 live-status tests. Four library tests remained ignored. The run unset `TRACR_DEV_CONTROL` and used the worktree's `.tmp` for `TMPDIR` and `GIT_CEILING_DIRECTORIES` to accommodate Unix sockets and keep fixture Git discovery isolated.
- `git diff --check` and `rustfmt --check --edition 2024 --config skip_children=true` passed on the changed Rust files. The repository-wide formatter also reports pre-existing differences in unrelated files.
