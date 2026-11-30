# Task 2 · Discover and focus Hyprland windows and Herdr panes

- Feature `switch-window-focus`
- Criteria AC-06, AC-07, AC-11
- Dependencies `[]`
- Status done

## Outcome

Build an isolated platform module to discover the current Tracr view's destination data and to focus an encoded destination. Keep the platform registration bounded and opaque for task 1. Hyprland must use an exact live window identity and handle Lua and legacy dispatch. Reject ambiguous or stale matches. Confirm focus through a readback. Support separate terminals across monitors and workspaces, including fullscreen. Integrate exact pane focus on one local Herdr TUI client and compose with Hyprland when needed. Explore reliable runtime window association using a per-view signal or other reliable evidence, including same-process terminal windows. Do not change desktop configuration. Record live evidence where available and distinguish mock checks from live coverage.

Q11 remains deferred.

## Shared edit areas

Standalone platform module and library module declaration.

## Acceptance checks

Run fixture tests for discovered, ambiguous, stale, and failed destinations with injected command and socket responses. Try a live same-workspace and cross-workspace spike with distinct windows and a single-client Herdr fixture when the desktop is reachable. Hand off the module contract.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-2` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-2`. Started at a08fd687638be158c289221d6915971d07544d95. Landed a5b1becb5c9aeb0f7ba6b9c59d6e1e2ebd0f2b85 after all seven adapter tests passed again on the rebased result.

## Adapter contract and acceptance evidence

- On Linux, call `session_focus::discover_current()` once the view has a real tty. Register its successful result as an opaque UTF-8 string with `REGISTRATION_VERSION` (`1`). The module caps the encoded payload at 1,024 bytes. A destination can contain a Hyprland window, a Herdr pane, or both.
- Call `session_focus::focus_if(&payload, revalidate)` with a callback that checks that the exact hosted view still displays and controls the session. The callback may run more than once for a composed jump or a dispatcher retry. Activation verifies the selected window and pane through platform readback. Errors distinguish unsupported or ambiguous environments, stale destinations, and platform failure. The module is public for the isolated task and live probe. Task 3 can restrict it to the TUI crate when it wires the caller.
- Hyprland discovery uses a random, temporary OSC title marker with terminal title push/pop. It then uses the compositor-scoped stable ID for exact targeting, independent of the restored title and emulator process ID. Requires Hyprland support for the `stableid:` selector. Fixture tests cover Lua and legacy dispatch responses.
- Herdr 0.9 uses separate API and client sockets. Discovery checks Linux socket metadata via `ss` and requires exactly one established client connection with a single local process owner. Peer descriptors duplicated within that process are allowed. On Hyprland, the probe writes the marker to the attached client's outer tty and restores its title without changing the Herdr title configuration. Activation verifies the API socket, the attached client identity, the pane's terminal identity, and the focused workspace, tab, and pane. Reconnecting the client invalidates the old registration.
- `cargo check --offline --lib` passed. `cargo test --offline session_focus --lib` passed seven injected fixtures covering exact discovery, title restoration, ambiguity, stale payloads and registrations, Lua and legacy dispatch, failed readback, Herdr single-client detection, and pane verification.
- Live Hyprland 0.56.2 with the Lua parser and a disposable Foot server passed discovery and focusing of two windows with identical titles and the same emulator PID. The adapter moved focus within one workspace, across ordinary workspaces, to a fullscreen window, and across monitors. Closing the target produced `Stale`. Both initial window titles and the original desktop focus were restored.
- Live Herdr 0.9.5 used a disposable server and one attached Foot client. The adapter switched from the initial view to workspace `w2`, tab `w2:t2`, and split pane `w2:p3`, and focused the enclosing Hyprland window from another Foot window. The Herdr window retained its configured title after discovery. A Wayland keyboard sequence reached the selected pane. The fixture shut down and original desktop focus was restored. No existing Herdr session or desktop configuration was changed.
