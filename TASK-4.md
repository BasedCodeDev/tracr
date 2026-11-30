# Task 4 · Verify parity with standalone Codex

- Feature — Native-feeling typing in Tracr
- Spec criteria — LAT-02, LAT-03, LAT-04, LAT-06
- Blocking task IDs — [1, 3]
- Status — done

## Outcome

The updated worktree build is verified against standalone Codex for
ordinary editing, with measured evidence for any remaining delay.

## Work and boundaries

- Rerun the PTY comparison from Task 1 and the visible Ghostty comparison
  after Tasks 2 and 3. Confirm notification mode and record the runtime
  identity for every embedded run.
- If a comparison misses its target, time input delivery, Codex's first
  matching composer update, host screen transfer, and the outer frame flush.
  Add focused optimization work with its own verification if those timings
  identify a Tracr bottleneck. Keep this task open until the fix is retested
  or a concrete blocker is recorded.
- Run focused terminal regressions and record the final measurement commands
  and results in the benchmark report.

## Acceptance

- The real-Codex comparison measures at least 100 edits per path and adds at
  most 5 ms at p95 in the PTY benchmark. Both debug and release results are
  recorded.
- In matched Ghostty runs, p95 key-to-glyph latency adds at most one display
  refresh and shows no recurring extra-frame stalls. Alternating between
  the two composers feels indistinguishable during ordinary editing.
- Rapid input, Unicode, Backspace, cursor movement, paste, release events,
  focus, resize, control handoff, and reattach pass focused checks.
  Compatible windows continue to share the same live terminal.

## Shared edit areas

`docs/input-latency-benchmark.md` and the benchmark from Task 1. Touch
terminal runtime code only for a bottleneck identified in a recorded trace.

## Progress and verification

- The matched debug phase trace (48 edits) measured p95 of 3.5 ms for
  input delivery, 27.6 ms from delivery to Codex's matching output,
  7.7 ms for the screen request and response, 3.3 ms for painting, and
  1.0 ms for the outer backend flush. The standalone p95 was 22.0 ms.
- The host sends changed rows and missing scrollback. The renderer skips
  default blank cells and directly draws regular ASCII and styled blanks.
- Final 120-edit PTY runs added 4.31 ms at p95 in debug and 2.39 ms in
  release. The 30-edit Ghostty runs added 1.38 ms at p95 in debug and
  measured 0.27 ms less in release, within one 16.68 ms refresh.
- The full Rust suite and focused protocol, startup, focus, and scrolling
  fixtures passed. The real Codex runs also checked ordered Unicode edits,
  cursor motion, Backspace, and paste.
- After restarting Tracr and resuming the affected session, the user
  confirmed that the session worked and typing felt responsive.
- [Results and reproduction commands](docs/input-latency-benchmark.md#real-codex-composer).
