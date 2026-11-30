# Native-feeling typing in Tracr

| Field | Value |
| --- | --- |
| Feature branch | `performance-optimization` |
| Local merge target | `main` |
| Status | Verified for closeout |
| Interview | Round 1 · Q1 resolved |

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

## Agreed design

### Establish a real Codex baseline

1. Extend the input benchmark with the real Codex composer. Reuse the
   isolated setup and prompt matching from `real_check.py`. Type, backspace,
   and move the cursor in a disposable session. Keep the prompt unsubmitted.
2. Compare standalone Codex and Codex inside Tracr using the same Codex
   binary, fixture, dimensions, and input sequence. Start an isolated host
   from the same Tracr build as the test window. Measure the normal worktree
   debug build and the release build in dedicated runs. Record the client
   and host versions, notification status, terminal dimensions, p50, p95,
   p99, and maximum.
3. Begin with this comparison. If a matched window and host meet the
   real-composer and Ghostty targets, the host upgrade and its verification
   are sufficient. Otherwise, time PTY input delivery, Codex's first
   matching composer update, host screen transfer, and the outer frame
   flush. Optimize the measured bottleneck and rerun the comparison.
   Consider changed-row transfer or lighter painting only if those stages
   account for the remaining delay.

### Require a Tracr host with output notifications

4. Keep one shared Tracr host. Increment the terminal-host protocol version
   so a host predating output notifications fails the existing version
   handshake. A window may open inline terminals after the version
   handshake and notification subscription both succeed.
5. When an older host is still running, show an actionable upgrade message
   in the browser. Tell the user to finish the live terminals in their
   original windows, close those windows, and retry the session once the
   old host has exited. Resume and Create retry the handshake in the updated
   window and show the specific reason if the host still rejects it. Use
   the existing idle host shutdown and startup path. Host replacement must
   preserve other windows and active sessions until they close normally.
6. Distinguish an incompatible version from failure to establish the
   notification connection with a current host. In the second case, show
   a retryable connection error. If an established notification channel
   subsequently drops, show the degraded state and retain the existing
   recovery behavior for that live connection. Opt-in diagnostics record
   the connection state and protocol version without capturing typing
   or session content.

## Acceptance

| ID | Observable result |
| --- | --- |
| LAT-01 | An isolated older host is rejected with the upgrade message. A matched window and host establish notifications, and the diagnostic identifies that state. |
| LAT-02 | In a dedicated run of at least 100 ordinary composer edits per path, p95 input-to-matching-PTY-output latency adds at most 5 ms over standalone Codex on the same machine. Record debug and release distributions. |
| LAT-03 | Compare real key-to-glyph feedback in Ghostty under the same display conditions. The p95 adds at most one display refresh over standalone with no recurring extra-frame stalls. An alternating direct/embedded manual check confirms typing feels indistinguishable. |
| LAT-04 | Rapid input, Unicode, Backspace, and cursor edits appear in the correct order. Paste, release events, focus changes, control handoff, resize, and reattach keep their established behavior. Embedded output remains authoritative. |
| LAT-05 | Disposable PTY tests cover a missing notification subscription and a dropped notification channel on a matched host. Each failure is visible and leaves the live terminal available. After an isolated older host exits normally, the updated window starts a matched host and enters notification mode. |
| LAT-06 | Two windows using the matched host can detach and reattach to one live terminal without creating a duplicate. Verification uses disposable windows and terminals. |

## Q1 · Host policy decision

The user chose to require a current host. Keep shared live-terminal behavior
between compatible windows and use the existing host lifecycle for the
upgrade. Faster polling for older Tracr hosts and per-worktree host
isolation are unnecessary. The matched-host comparison determines whether
any additional latency optimization is needed.

## Verification

Reviewed feature `24d0c95` against local `main` at `53a3268`. The
closeout also simplified a conditional in the changed-row regression test.

- LAT-01, LAT-05, LAT-06 — The isolated terminal transport fixture
  passed for an older host, same-window retry after replacement,
  subscription rejection, side-channel loss, and same-child reattachment.
  The startup trace fixture passed.
- LAT-02, LAT-03 — Both profiles met the PTY and Ghostty budgets recorded
  in the benchmark report. After restarting, the user resumed the affected
  session and confirmed that it felt responsive.
- LAT-04 — The real composer input checks and focused focus, scroll, resize,
  ownership, and handoff checks passed. The full Rust suite passed 475
  tests with 10 ignored, and the Python unit suite passed 61 tests.

Checked with `cargo test --locked --offline -j 4`,
`python -m unittest discover -s tests`, and the isolated startup and
terminal transport fixtures. The repository-wide formatting and strict
Clippy failures reproduce on the target baseline. The extended share
fixture also hits the same final title assertion on the archived and
current builds. These baseline findings leave the feature criteria above
verified.
