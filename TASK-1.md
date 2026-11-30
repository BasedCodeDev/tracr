# Task 1 · Measure real Codex composer latency

- Feature — Native-feeling typing in Tracr
- Spec criteria — LAT-02, LAT-03, LAT-04
- Blocking task IDs — []
- Status — ready

## Outcome

A repeatable comparison of the idle Codex composer in standalone Ghostty and
inside Tracr establishes whether a matched window and terminal host already
meet the latency goals.

## Work and boundaries

- Add an opt-in real Codex workload to the input benchmark. Reuse the
  disposable Codex home and prompt matching from the real acceptance fixture.
  Drive the same Codex executable, fixture, dimensions, and editing sequence
  directly and through Tracr. Include ordinary typing, Backspace, and cursor
  movement. Leave the composed text unsubmitted.
- Use a private Tracr runtime in each benchmark run. Verify that the window
  and host are from the matched build and that notifications are active.
  Record the runtime identity and capability with the measurements.
- Run standalone, worktree debug, and release cases independently of builds.
  Measure PTY output, then compare visible typing in Ghostty under the same
  display conditions. Preserve the existing synthetic cases for comparison.

## Acceptance

- The benchmark verifies the expected composer edit and captures at least 100
  edits per path. It reports the terminal dimensions, window and host
  identities, notification status, p50, p95, p99, and maximum.
- Record the difference from standalone against the 5 ms PTY p95 target,
  the Ghostty frame comparison, and whether typing felt indistinguishable.
  Record a miss with its evidence so Task 4 can investigate it.
- The fixture uses disposable homes, hosts, and sessions. It releases only
  resources it created.

## Shared edit areas

`scripts/benchmark_input.py`, real Codex fixture helpers, and
`docs/input-latency-benchmark.md`. Task 4 consumes the harness and appends
the final measurements.

## Progress and verification

- Created from the agreed spec. Baseline capture pending.
- Verification results — pending.
