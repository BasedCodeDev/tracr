# Input latency implementation plan

Typing is the first priority. Scrolling and navigation are the second.
Escape is an independent correctness fix. The
[benchmark report](input-latency-benchmark.md) records the original results.
Rerun the benchmarks on the implementation base before changing behavior.

Use release builds for the latency targets. Record debug results alongside
them because the development preview runs a debug build. Automated tests
should assert ordering, state, and deadline behavior. Compare p50, p95, and
maximum latency in repeatable local PTY runs. Check the visible result in
Ghostty because the PTY measurement ends before the emulator paints.

## 1. Reduce the time from typing to visible echo

### 1.1 Extend the quiet-typing benchmark

- **Work** — Extend [benchmark_input.py](../scripts/benchmark_input.py) to run
  the same synthetic echo child with the browser both settled and processing a
  controlled Git discovery workload. Use the existing split between key-to-child
  and child-to-PTY timings. Keep the current streaming case for regression
  comparison.
- **Acceptance** — Capture comparable release and debug baselines on the same
  machine. Verify that the loaded case overlaps discovery and that each
  recorded key produces its matching echo. Record idle draw and polling counts
  so the implementation can be checked for periodic work.

### 1.2 Wake the terminal host when the PTY produces output

- **Work** — In [inline_terminal.rs](../src/inline_terminal.rs) and
  [terminal_host.rs](../src/terminal_host.rs), have the PTY reader signal the
  host after it queues output or observes closure. Coalesce readiness signals
  while a drain is pending. Keep the existing bounded output queue and give
  requests a turn between bounded drains. Publish readiness to watching windows
  after the terminal revision or exit state advances.
- **Acceptance** — A child that produces output while the host is idle wakes
  it without waiting for the 10 ms idle poll. Tests cover output arriving
  during a drain, multiple terminals producing output, and final output before
  exit. Input ordering and PTY backpressure still work.

### 1.3 Wake the UI and fetch the changed display

- **Depends on** 1.2 for host readiness and 1.1 for the before-and-after comparison.
- **Work** — Add an optional notification connection to
  [terminal_host.rs](../src/terminal_host.rs). Keep framed request/reply traffic
  on the existing connection. Subscribe to the current display and include
  its last seen revision so output arriving during subscription is observable.
  Notifications carry readiness. The UI fetches the actual display through
  the existing cursor-based `Poll` request.
- **Work** — In [terminal_input.rs](../src/terminal_input.rs),
  [tui.rs](../src/tui.rs), and
  [inline_terminal/shared.rs](../src/inline_terminal/shared.rs), wait on stdin
  and notification readiness together. On a notification, let the affected
  display poll bypass its 30 ms throttle and render the updated terminal on the
  next pass. Update subscriptions on terminal switches and preview changes.
  Fall back to the existing timed polling if notifications are unavailable or
  disconnect. Preserve host compatibility checks and active child processes.
- **Acceptance** — Aim for quiet echo at **16 ms p95 or less** through PTY
  output in release, compared with the roughly 43 ms baseline. Measure the
  loaded case as well and repeat it after section 2. Verify that idle windows
  avoid redundant redraws and that a terminal switch, detach, reattach, or
  notification failure leaves input delivery and display updates working.
  Confirm ordinary typing in Ghostty and compare the streaming regression run.

## 2. Keep scrolling and navigation responsive

### 2.1 Measure single moves and sustained scrolling

- **Work** — Extend the PTY harness to send wheel events and held Up/Down keys
  alongside isolated navigation keys. Use the 20-session fixture and the
  5,000-session, 100-folder fixture. Capture the large case while discovery is
  active and once it has settled. Time isolated input to the first matching
  frame. For bursts, record time to the first movement, gaps between frame
  updates, and the final selection or viewport position.
- **Acceptance** — Verify the first visible response, a direction reversal,
  and release behavior. After release, verify that stale repeats do not
  continue moving the selection. The workload should confirm that background
  discovery completes.

### 2.2 Reuse the browser data used for selection and drawing

- **Depends on** 2.1 for the before-and-after comparison.
- **Work** — Trace the callers of `Browser::all`, `Browser::folder_rows`,
  and `session_tree` in [browser.rs](../src/browser.rs) and
  [tui.rs](../src/tui.rs). Reuse the merged catalog and the derived folder and
  session rows across selection, panel layout, drawing, and age scheduling.
  Extend the existing folder-row snapshot so layout can use it before draw.
  Compute folder totals by walking each session's applicable ancestors and
  group open conversations by folder once per rebuild.
- **Work** — Tie invalidation to the data each view reads. Cover inventory,
  live status and titles, folder ownership and worktree topology, terminal
  folders, scope, expansion, and archive visibility. Keep selection and
  viewport state separate so movement and resize can reuse the underlying
  rows when the catalog has stayed the same.
- **Acceptance** — A settled navigation key or wheel step does not rebuild the
  merged catalog or the folder tree. Compare rendered rows and totals for
  nested folders, linked worktrees, missing folders, and archived sessions.
  Check that live and topology changes are reflected without a manual refresh.

### 2.3 Limit the work Git discovery puts on the input path

- **Depends on** 2.2 for the shared catalog and row data.
- **Work** — In [git_discovery.rs](../src/git_discovery.rs) and
  [tui.rs](../src/tui.rs), refresh the candidate set when its actual inputs
  change. Reuse the pre-update tree to find navigation ancestors. Apply
  queued ownership and inventory results in a bounded batch, then decide
  once whether visible topology changed and navigation recovery is needed.
  Let pending input and the first responsive frame run between batches.
- **Acceptance** — Discovery converges during sustained scrolling, rejects stale
  results, and preserves a valid selection and viewport. Test recovery when the
  selected folder really disappears. Aim for **50 ms p95 or less** for isolated
  movement in the large release fixture during and after discovery. Apply the
  same target to the first response and p95 frame gaps during sustained
  navigation. Compare quiet typing under discovery again against ticket 1.3.

## 3. Make bare Escape predictable

### 3.1 Use one Escape deadline in the input reader

- **Depends on** no performance change in sections 1 or 2. Coordinate edits to
  `Reader::poll` with ticket 1.3.
- **Work** — In [terminal_input.rs](../src/terminal_input.rs), derive the
  ambiguity deadline from the pending sequence timestamp. In each poll
  iteration, use the same time sample to decide whether to decode now and to
  cap the wait. After the short poll expires, check the decoder deadline before
  returning an input timeout. Preserve the 25 ms ambiguity window and bound
  retries if the decoder is still holding an incomplete sequence.
- **Acceptance** — Use a controlled clock or wait stub to cover expiry just
  before the poll, expiry during the poll, arrow or Alt bytes arriving before
  expiry, and explicit Escape packets. Check incomplete input for a busy loop.
  In the small release fixture, aim for **30 ms p95 or less** when closing
  Actions with a bare Escape. Inspect all samples for the former idle-length
  stall as well, since an intermittent stall can fall outside p95.

Land the benchmark extensions and behavior changes in separate commits.
Attach the relevant before-and-after measurements to each behavior change
and record any remaining gap to the targets.
