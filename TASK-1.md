# Task 1 · Register live Tracr views and resolve session destinations

- Feature `switch-window-focus`
- Criteria AC-02, AC-03, AC-05, AC-07
- Dependencies `[]`
- Status done

## Outcome

Build the terminal-host contract for registration, active display updates, destination lookup and revalidation. Give each connected TUI client a distinct identity and keep live display state separate from remembered views and controller state. Report only registrations actually displaying and controlling the exact hosted session. Dispose of registrations on disconnect. Handle an open racing with a concurrent launch without accidentally taking control. Preserve existing protocol upgrade and recoverable host-disconnect behavior. Use an opaque, bounded, versioned platform registration payload so task 2 owns environment interpretation. Document the contract for task 3.

Q11 remains deferred.

## Shared edit areas

Host dispatch, wire and shared terminal manager.

## Acceptance checks

Exercise two connections, current controller elsewhere, view switched, same requester, disconnect and stale lookup. Exercise a concurrent launch outcome and verify lookup does not modify input or display size.

## Host contract for Task 3

- Protocol 5 gives each command connection its own view identity and starts it with no platform payload or displayed terminal. The notification channel has no view registration. An interrupted startup can retry as before. After a live command disconnect, a window must reopen before it can use terminal IDs from a replacement host.
- Refresh the platform through the owned manager's `register_view`. Pass the adapter's nonzero payload version and opaque UTF-8 string of up to 4,096 bytes, or pass `None` if unavailable. Refresh preserves the view ID and displayed terminal. Host disconnect removes the registration.
- Use `publish_display` at semantic display changes, passing the displayed hosted terminal ID or `None` when the terminal is cleared. A dialog over an active session leaves its registration intact. Preview polling, keyboard focus, remembered folders, and the last attachment are independent.
- `destination(id)` returns `Here`, `Elsewhere(snapshot)`, or `Absent` based on the live display and input controller of that exact PTY. An elsewhere snapshot may have no platform payload. Resolve the platform target and call `revalidate_destination` before activation. A display switch, registration change, transfer of control, session identity change, shutdown, or disconnect can invalidate the snapshot.
- `launch_for_navigation` returns `None` after opening a new PTY. `Some(id)` means another launch already opened that terminal and this request left it untouched. Route that ID through the same existing-terminal navigation policy as any other open. Preview and legacy launch callers retain their current behavior.
- `open_existing(id, false)` returns `Some(snapshot)` without attaching when another eligible view is available and `None` after opening locally. With `fallback: true`, the host opens read-only while any other view still displays and controls the terminal and otherwise opens locally with control. It decides and reads the control state in the same request. Publish the display after the local open becomes visible.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-1` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-1`. Starting tip a08fd687638be158c289221d6915971d07544d95 verified. Landed e4323996bb82a6b2b8a7a9f3b1cd38ea7202c9c7.
- cargo test --locked --offline --target-dir .tmp/task-1-target --lib terminal_host::tests passed all 10 host tests, including two Unix command connections, stale snapshots, and concurrent reuse with unchanged control and terminal size.
- cargo test --locked --offline --target-dir .tmp/task-1-target --lib passed 328 tests with 4 ignored.
- cargo clippy --locked --offline --target-dir .tmp/task-1-target --lib --no-deps completed with the existing two TUI warnings and an unused-method warning for the new manager APIs awaiting Task 3 callers. The previous large reply lint cleared.
- rustfmt --check --edition 2024 --config skip_children=true src/terminal_host.rs src/inline_terminal/shared.rs src/inline_terminal.rs and git diff --check passed.
- The coordinator rebased the task against its starting tip, inspected the diff, and independently reran all 10 host tests successfully before landing.
