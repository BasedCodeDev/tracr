# Native-feeling typing in Tracr

| Field | Value |
| --- | --- |
| Feature branch | `performance-optimization` |
| Local merge target | `main` |
| Status | Draft pending host-policy confirmation |
| Interview | Round 1 · Q1 open |

## Problem and evidence

Typing at an idle Codex prompt in a freshly opened Tracr window on the
performance worktree still feels delayed. The same user reports that Codex
running directly in Ghostty feels immediate. The acceptance experience is the
inline Codex composer during ordinary editing.

On 30 November, the running worktree window's Unix socket was connected to
an older host from the main checkout. The window executable supported
`NotificationChannel` and `WatchDisplays`. The running host executable
supported neither, so the client's optional notification probe fell back to
timed polling. A prior synthetic echo run measured about **43 ms p95** with
the new client and old host and about **3.3 ms p95** with a matched release
client and host. Those measurements stop at Tracr's PTY output. They establish
the cost of the fallback and leave the real Codex composer and physical
display to be verified.
[Input latency measurements](docs/input-latency-benchmark.md)

## Settled requirements

- Keep Codex interactive inside Tracr. Success means ordinary typing in the
  idle composer feels as immediate as typing in standalone Codex in Ghostty.
- Reproduce on the worktree launch path the user runs. Compare release and
  debug builds and record which host each window actually uses.
- Preserve live terminal ownership, input order, and reconnect behavior.
  Benchmark with disposable sessions. Leave the currently running user's
  windows and terminal hosts available throughout implementation and testing.
- Cover fresh idle composers first. Exercise existing terminal behavior as
  regression coverage. Catalog navigation, response streaming performance,
  and Escape tuning are outside this follow-up's performance targets.

## Proposed design

### Establish a real Codex baseline

1. Extend the local input benchmark with a real Codex case. Reuse the
   isolated Codex fixture setup and composer detection already used by
   `real_check.py`. Create a disposable home and session. Type, backspace, and
   edit the prompt without submitting it. Compare the same Codex binary,
   session fixture, dimensions, and input sequence directly and inside Tracr.
2. Measure three launch paths in the same environment. Run Codex directly,
   run Tracr with a private host built from the current code, and run the
   current window against an isolated legacy host. Exercise the normal
   worktree debug launch and compare release separately. Record the client
   build, host capability, terminal dimensions, p50, p95, p99, and maximum.
3. Report the negotiated display mode in opt-in diagnostics as
   `notification` or `polling`. Emit the mode at connection and when a
   notification connection fails. Keep typed content, prompts, and session
   data out of diagnostic output.

### Keep one shared host with a faster polling fallback · Q1 recommendation

4. Keep notification-capable hosts on the event-driven path. When the
   optional notification channel is unavailable, arm a short display-refresh
   window after successful interactive keyboard writes to the active terminal.
   Schedule polls at roughly 2, 5, 9, 15, and 24 ms after the last write, waking
   the UI at the next deadline. Merge new keys into the existing window, cap
   the cadence to one outstanding poll with at least 2 ms between requests,
   and drop elapsed deadlines instead of replaying them. Prioritize queued
   keyboard input over a due refresh. End the window on expiry, terminal
   switch, loss of control, detach, or disconnect. Resume the existing
   background cadence when the window ends.
5. Use host-confirmed screen changes for every visible edit. Reuse the
   existing cursor-based request, input queue, and control checks. Keep the
   new refresh deadline local to the interactive terminal and avoid changing
   the wire format. Verify that closing and reopening the worktree window can
   still reattach to the original live PTY on the shared host.
6. If the matched host or accelerated fallback misses the real-composer
   target, time the input request and PTY delivery, Codex's first matching
   composer update, host screen transfer, and outer frame flush. If the trace
   identifies full-screen transfer or paint as the bottleneck, prototype
   revisioned changed rows or a direct terminal redraw path in isolation.
   Adopt a larger change only if it measurably closes the gap and preserves
   cursor movement, styles, scrollback, resize, and reconnect behavior.

## Acceptance

| ID | Observable result |
| --- | --- |
| LAT-01 | The reproduction identifies the connected host and reports the negotiated mode. An isolated legacy host reports polling and a matched host reports notifications. |
| LAT-02 | In a dedicated run of at least 100 ordinary composer edits per path, p95 input-to-matching-PTY-output latency adds at most 5 ms over standalone Codex on the same machine. Record the distributions for both build profiles and both host modes in scope. Record the last known-good host and window pairing with the results. |
| LAT-03 | Compare real key-to-glyph feedback in Ghostty under the same display conditions. The p95 adds at most one display refresh over standalone with no recurring extra-frame stalls. An alternating direct/embedded manual check confirms typing feels indistinguishable. |
| LAT-04 | Rapid input, Unicode, Backspace, and cursor edits appear in the correct order. Paste, release events, focus changes, control handoff, resize, and reattach keep their established behavior. Embedded output remains authoritative. |
| LAT-05 | A legacy-host PTY fixture verifies that keyboard input starts and rearms a bounded refresh window. The fixture verifies retirement on expiry, a terminal/control change, and notification recovery. Idle polling and draw rates return to baseline once typing stops. A matched host uses notifications without the fallback timer. |
| LAT-06 | Two worktree windows on the same host can detach and reattach without creating a duplicate terminal. Opening the worktree during verification leaves other windows and sessions available. |

## Open decision

### Q1 · Host policy

Should the worktree keep sharing live terminals with the older host and
make that path responsive?

**Recommendation** — Keep the shared host. Improve its polling after typing
so the user can reattach to an already-running Codex session and benefit
without coordinating an upgrade. A separate worktree host would let it use
notifications immediately. In that design, live terminals would stay on their
original host and the spec would need to define how the user returns to them.
