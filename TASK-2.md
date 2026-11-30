# Task 2 · Require a notification-capable terminal host

- Feature — Native-feeling typing in Tracr
- Spec criteria — LAT-01, LAT-05, LAT-06
- Blocking task IDs — [1]
- Status — blocked

## Outcome

A Tracr window connects to one shared, notification-capable host. A host
from an older build produces an actionable upgrade message and keeps
serving the windows already connected to it.

## Work and boundaries

- Increment the host protocol version. Require both the version handshake
  and a successful notification subscription before enabling inline
  terminals. Carry the failure reason into the browser so an incompatible
  version and a failed subscription on a current host have distinct
  messages.
- Use the existing idle shutdown and spawn paths for replacement. The
  upgrade message directs the user to finish live terminals through their
  original windows, close those windows, and reopen the updated window
  after the old host exits. Report startup connection status and protocol
  version through opt-in diagnostics.
- Use isolated IPC fixtures. Keep a compatible host's catalog and
  command connection available to other windows while exercising a failed
  connection attempt from a new window.

## Acceptance

- An isolated old host rejects the new connection and remains available to
  its existing client and live terminal. The new browser shows the upgrade
  message. After the old client and terminal close normally, the updated
  window starts a matched host through the standard runtime path.
- A current host with an unavailable notification subscription shows a
  retryable connection error and leaves an existing terminal available to
  its owning window. Reopening after subscription succeeds enables the
  inline terminal.
- Two windows that negotiate successfully with the matched host can detach
  and reattach to the same live terminal. Diagnostics identify successful
  notification mode without logging typing or session content.

## Shared edit areas

`src/terminal_host.rs`, browser connection setup in `src/tui.rs`, and
terminal-host test fixtures. Task 3 follows this task in the same areas.

## Progress and verification

- Waiting for the real Codex baseline in Task 1.
- Verification results — pending.
