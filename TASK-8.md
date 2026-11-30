# Task 8 · Select and acknowledge shared attention items

- Feature `switch-window-focus`
- Criteria AC-16, AC-17, AC-19, AC-20
- Dependencies `[1]`
- Status done

## Outcome

Implement the shared selection policy as a host-owned data structure ready for task 6 to wire into navigation. Consume currently reachable candidates with exact session and attention-item identity, priority, and time first waiting. Rank waiting approvals and input ahead of completed turns, then oldest first. Use deterministic ties. Skip the current view and allow the caller to exclude failed or stale candidates for a single request. Track successful visits across the cycle and shared acknowledgements of completed turns. New requests can re-enter immediately for a previously visited session. Keep storage bounded to live session state and keep policy independent of compositor, IPC and TUI types. Record the internal API and assumptions for task 6.

Q11 remains deferred.

## Shared edit areas

New attention selection module and its library module declaration. Coordinate the module declaration with task 2.

## Acceptance checks

Exercise three candidates across different sources with mixed priorities, deterministic cycling, and exhaustion. Check fresh requests from an already visited session, global acknowledgement of a specific completed turn, replacement by a newer turn, current view, and stale or failed destinations. Verify that task 6 can mark a visit only after focus succeeds.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-8` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-8`. Started at 5e3999dc9dc06a42795c7e7fa0e2cc8848302dae. Landed 14f20f573e2b8e3b5aaaa4b263a9a78a02c16fc0 after all seven focused tests passed again on the rebased result.

### Attempt 1 implementation handoff

- Branch `based-task/switch-window-focus/task-8` started at `5e3999dc9dc06a42795c7e7fa0e2cc8848302dae`. The implementation commit on that branch is ready for coordinator verification.
- The host owns an `AttentionQueue`. Use `publish(&SessionKey, AttentionItem, Instant)` with a stable exact ID for each `Waiting` approval or input request and each `Completed` turn. Supply the host-local first waiting or ready time. Repeat publication preserves the first timestamp and visit for the same item. Use `clear` when no item is actionable and `retain_sessions` with actual hosted sessions to bound storage. Unreachable controllers and swaps leave the session state intact.
- Use `select` with reachable controller session keys, the session controlled by the source view if any, and a request-local `BTreeSet<AttentionTarget>`. It ranks unvisited items first, then waiting items, elapsed waiting age, and the full session key. When every reachable item has been visited, successful focus on a visited item starts a new cycle. A reachable unvisited item stays in the current cycle when it belongs to the source view or is excluded for a failed focus.
- Use `AttentionSelection::target` to access the exact session and item ID. Revalidate with `is_current` and the live destination registry before focus. If focus fails or the target becomes stale, exclude the exact target and retry the same request. Call `record_focus` after successful focus. A stale selection cannot mark a replacement item or advance the cycle.
- Before selecting for Done & next, call `acknowledge_completed` for the exact latest published completed turn. Acknowledgement persists when a session is cleared, changes controllers, or has no reachable view. A new completed turn or waiting request remains eligible. An unpublished completed turn must be supplied by the authoritative observation before it can be acknowledged.
- `cargo test --offline --lib attention_queue::tests` passed all seven tests, including priority and age, ties across sources, cycling, source and retry exclusions, timestamp stability, publication replacement, and acknowledgement across reachability changes. `rustfmt --edition 2024 --check src/attention_queue.rs` and `git diff --check` passed.
