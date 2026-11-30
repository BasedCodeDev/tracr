# Task 3 · Report a dropped notification connection

- Feature — Native-feeling typing in Tracr
- Spec criteria — LAT-04, LAT-05
- Blocking task IDs — [2]
- Status — done

## Outcome

A window that loses its established notification channel shows that
terminal updates are degraded and keeps the live command connection usable.

## Work and boundaries

- Distinguish notification readiness, ordinary inactivity, and channel loss
  in the display-read path. On channel loss, use the existing immediate
  display check and timed recovery path for the already-connected terminal.
- Surface the degraded state in the browser and opt-in diagnostics. Present
  the change once per incident while leaving the composer usable. Keep
  keyboard forwarding and terminal ownership on the established command
  connection.

## Acceptance

- A matched-host fixture drops only the notification channel after a
  successful subscription. The window reports the degraded state, the child
  stays live, and typed characters still arrive in order with visible echo.
- The closed notification descriptor leaves the poll set. The failure
  produces one state transition and no busy loop. A newly opened compatible
  window can attach with working notifications.

## Shared edit areas

`src/terminal_host.rs`, terminal polling and status in `src/tui.rs`, and
terminal-host fixture coverage introduced by Task 2.

## Progress and verification

- A dropped side channel is removed from polling, triggers a display refresh,
  and shows a persistent status. The opt-in trace records the loss after
  startup has settled.
- Seven terminal host unit tests passed. The disposable
  `terminal_transport_check.py` and `startup_trace_check.py` passed. The
  test dropped only the owner's side channel, verified one loss event and
  ordered input with visible echo, then attached another window to the same
  child with working notifications.
