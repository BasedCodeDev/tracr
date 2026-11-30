# Task 4 · Verify parity with standalone Codex

- Feature — Native-feeling typing in Tracr
- Spec criteria — LAT-02, LAT-03, LAT-04, LAT-06
- Blocking task IDs — [1, 3]
- Status — blocked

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

- Waiting for the benchmark and both host changes.
- Verification results — pending.
