# Tracr input latency benchmark

Measured source revision `793bb00` on Linux x86-64 with a Ryzen 9 9950X3D,
Rust 1.99.1, and Python 3.14.8. The benchmark writes one key at a time into
Tracr's outer PTY and clocks the corresponding output. Browser samples
include the frame that shows the expected selection or closes the Actions
menu. Embedded-terminal samples include the first bytes showing a distinct
echo from a raw-mode child. The child also records when it read the key and
started writing the echo, using the same monotonic clock.

The default PTY is 120 columns by 30 rows. Each browser workload uses 60
navigation samples, 40 legacy Escape samples, and 20 explicit Escape samples.
Each embedded workload uses 60 echo samples. Tables show median and
nearest-rank p95 in milliseconds. The workloads use a disposable catalog,
Git repository, terminal host, and fake Codex process. The measurements end
at Tracr's PTY output, before terminal-emulator painting. The fixture does
not capture live session updates, inference, or a populated Git graph.

## Embedded typing

| Build and output workload | Key to child p50 / p95 | Key to echo p50 / p95 |
| --- | ---: | ---: |
| Release, quiet | 0.08 / 0.26 | 43.02 / 43.44 |
| Release, continuous ANSI updates | 0.08 / 0.84 | 43.02 / 44.06 |
| Debug, quiet | 0.19 / 0.41 | 50.03 / 53.07 |
| Debug, continuous ANSI updates | 0.15 / 0.59 | 50.04 / 52.54 |

The release child usually starts the echo within a fraction of a millisecond.
The delay comes after that. The UI can block on stdin for 40 ms while busy, the remote terminal view
limits display polls to one per 30 ms, and the host checks PTY output between
requests with a 10 ms idle timeout. A new child echo does not wake the
UI's stdin poll. [UI loop](../src/tui.rs#L8735),
[remote view](../src/inline_terminal/shared.rs#L268),
[host loop](../src/terminal_host.rs#L493)

The controlled runs below use the same optimized scratch build and change
only the listed intervals. The 1 ms values are diagnostic controls. A
production change can use an output notification to wake the UI.

| UI / remote / host interval (ms) | Key to echo p50 / p95 |
| --- | ---: |
| 40 / 30 / 10 | 43.01 / 43.57 |
| 40 / 30 / 1 | 42.97 / 43.57 |
| 1 / 30 / 10 | 24.58 / 41.94 |
| 1 / 1 / 10 | 7.58 / 9.04 |
| 1 / 1 / 1 | 4.40 / 5.70 |

## Escape

Closing Actions with a bare Escape byte has a 25 ms ambiguity timeout while
the decoder waits for a possible escape sequence. The input reader checks
the age of the pending byte twice. If it crosses 25 ms between the two
checks, the reader can skip the short wait without decoding the key and
enter the regular stdin poll for as long as the remaining idle timeout.
An explicit Escape packet already contains the complete key.
[Input reader](../src/terminal_input.rs#L682)

| Optimized build, 20 sessions | Bare Escape p50 / p95 | Explicit Escape p50 / p95 |
| --- | ---: | ---: |
| Stock | 27.78 / 221.93 | 2.70 / 2.97 |
| Scratch build with one timeout calculation | 27.70 / 27.90 | 2.78 / 2.92 |

Three of 40 bare Escape samples exceeded 100 ms in the stock run. The
maximum was 230.17 ms. The scratch version reused one remaining duration
for both the expiry decision and the poll limit. Its maximum was 28.08 ms.

## Session navigation

| Catalog | Release key to frame p50 / p95 | Debug key to frame p50 / p95 |
| --- | ---: | ---: |
| 20 sessions in one folder | 2.4 / 2.6 | 4.0 / 5.5 |
| 1,000 sessions in one folder | 12.5 / 16.1 | 25.3 / 30.4 |
| 5,000 sessions in one folder | 58.9 / 68.9 | 133.8 / 155.4 |
| 5,000 sessions across 100 folders during Git discovery | 587.9 / 616.5 | — |

For 20 sessions, doubling both terminal dimensions from 120×30 to 240×60
raised release p95 from 2.6 to 3.3 ms. Catalog size had a much larger effect
in this workload. The development preview builds and runs the debug
binary, which compounds this cost. [Development preview](../dev.sh),
[Watch launcher](../scripts/dev_watch.py#L74)

Scratch timing probes measured folder-row construction separately from
the draw. Median time spent building the folder rows grew from 0.08 ms
with 20 sessions to 15.60 ms with 5,000 in one folder. In the 5,000-session
run the median frame-draw block took 9.43 ms, and the deadline calculation
after the draw took 4.34 ms. These medians span the redraws during the
browser workload, including the Actions menu probes.

With the catalog spread across 100 folders, the first navigation samples
overlapped background Git discovery. Each discovery batch triggered about
95 ms of candidate rebuilding, 280 ms in discovery polling and applying
the batch, and 90 ms in Git preview preparation. The main draw then spent
another 90 ms building the folder rows. The discovery batch builds a folder
list before applying updates, asks for navigation ancestors through
another list build, and builds the list again to detect changes. After
discovery settled, the fixture still spent about 90 ms building folder
rows during layout and another 90 ms before drawing. The late, explicit
Escape samples in this run had a median of 191 ms.
[Discovery scheduling](../src/tui.rs#L8304),
[Discovery batch](../src/git_discovery.rs#L133),
[Panel layout](../src/tui.rs#L1379)

The loop rebuilds folder rows for each redraw. Folder totals walk the
catalog for each visible tree row, and the folder view separately groups
open conversations. Session selection, drawing, and relative-age
scheduling also request fresh session views. Each request can clone and
merge the catalog before filtering and sorting it.
[Folder model](../src/browser.rs#L1234),
[Catalog merge](../src/browser.rs#L972),
[Session selection](../src/tui.rs#L525),
[Frame rebuild](../src/tui.rs#L8690),
[Age scheduling](../src/tui.rs#L1660)

## Reproduce

Run from the worktree root with Git and Python 3. The benchmark needs PTYs
and permission to connect to its isolated Unix socket.

```sh
cargo build --release --locked --offline
cargo build --locked --offline
python3 -B scripts/benchmark_input.py target/release/tracr browser
python3 -B scripts/benchmark_input.py target/release/tracr browser --count 1000
python3 -B scripts/benchmark_input.py target/release/tracr browser --count 5000 --folders 100
python3 -B scripts/benchmark_input.py target/debug/tracr browser --count 5000
python3 -B scripts/benchmark_input.py target/release/tracr embedded
python3 -B scripts/benchmark_input.py target/release/tracr stream
```

The harness emits the raw sample times and summary statistics as JSON.
Use `--navigation-only` to skip the Escape probes when comparing catalogs.

## After the latency changes

The first pass used an optional terminal readiness channel, reused the
browser's catalog and derived rows, gave input a turn between Git discovery
batches, and checked the Escape deadline before returning a poll timeout.
The [implementation plan](input-latency-plan.md) defines the workloads and
targets. The baseline below was rebuilt from `0e5ae11` on the same machine.

| Input to visible PTY output | Stock p50 / p95 (ms) | Updated p50 / p95 (ms) |
| --- | ---: | ---: |
| Quiet typing, release, discovery settled | 43.01 / 43.27 | 2.71 / 3.29 |
| Quiet typing, release, discovery active | 66.62 / 76.83 | 2.98 / 3.58 |
| Quiet typing, debug, discovery settled | 49.41 / 50.97 | 8.74 / 10.64 |
| Quiet typing, debug, discovery active | 86.33 / 135.25 | 9.22 / 11.00 |
| ANSI streaming echo, release | 42.94 / 43.35 | 2.63 / 4.18 |
| 5,000 sessions across 100 folders, release, discovery active | 598.22 / 611.86 | 2.60 / 10.70 |
| Same catalog, release, discovery settled | 232.76 / 240.30 | 2.66 / 13.23 |
| Bare Escape, release | 27.64 / 216.86 | 27.66 / 27.94 |

The longest bare Escape sample fell from 247.90 to 28.30 ms.
A separate settled-idle run, taken after the startup drawer hint expired,
saw zero frames and 12 process write syscalls in 500 ms on each build. The
syscall count includes all writes and serves as an idle activity proxy.
The updated client also delivered input and echo with the stock host through
the polling fallback. A Ghostty smoke test delivered three typed characters
in order and visibly rendered the final echo.

| 5,000-session navigation run | Single move p95 (ms) | Held-key first / gap p95 (ms) | Wheel first / gap p95 (ms) |
| --- | ---: | ---: | ---: |
| Release, discovery active | 10.70 | 5.86 / 43.32 | 8.55 / 43.91 |
| Release, discovery settled | 13.23 | 2.52 / 45.10 | 2.70 / 35.23 |
| Debug, discovery active | 15.62 | 16.71 / 47.47 | 5.89 / 46.09 |
| Debug, discovery settled | 20.36 | 5.60 / 49.48 | 5.90 / 36.58 |

Burst inputs arrived about 35 ms apart. The active release run overlapped
discovery for all 40 isolated samples and all 20 scroll bursts. The selection
and viewport reversed correctly and showed zero late changes in the
post-burst observation window. One run performed alongside a full test build
exceeded the navigation targets, so run performance comparisons independently
of compilation and test workloads.

```sh
python3 -B scripts/benchmark_input.py target/release/tracr embedded --discovery settled
python3 -B scripts/benchmark_input.py target/release/tracr embedded --discovery active
python3 -B scripts/benchmark_input.py target/release/tracr browser --discovery active \
  --navigation-only --scroll --count 5000 --folders 100 --samples 40
python3 -B scripts/benchmark_input.py target/release/tracr browser --discovery settled \
  --navigation-only --scroll --count 5000 --folders 100 --samples 40
```

## Real Codex composer

The earlier synthetic workloads measured Tracr's terminal path. This follow-up
uses Codex CLI 0.172.0 and verifies that each timed edit changes the real
composer as expected. Each PTY run uses a disposable Codex home and Tracr
runtime. The harness confirms that the window and host run the same Tracr
executable, that both command and notification sockets are connected, and that
both Codex PTYs have the same dimensions. No prompt is submitted.

### Where the debug build spent time

A separately instrumented debug build recorded 48 edits with a matched
notification host. It correlated the edits with the child PTY, host response,
and outer frame through monotonic timestamps. It recorded stage names and
timestamps only.

| Phase | p50 (ms) | p95 (ms) |
| --- | ---: | ---: |
| Input injection to write to the child PTY | 0.16 | 3.52 |
| Child write to matching Codex output | 13.80 | 27.64 |
| Read and parse the matching output in the host | 0.11 | 0.15 |
| Host parser update to window display request | 2.50 | 4.22 |
| Display request and reply round trip | 5.65 | 7.72 |
| Apply the reply and prepare to draw | 0.34 | 0.42 |
| Paint the outer frame | 2.09 | 3.25 |
| Flush the outer terminal backend | 0.58 | 1.03 |

The instrumented run measured 42.06 ms embedded and 22.00 ms standalone at
p95. Several edits produce an intermediate cursor update, so the individual
phase percentiles need not add up to the end-to-end percentile.

The host now sends changed live rows and missing history. Each window reports
the row revisions it has received, so multiple windows can follow the same
terminal at their own pace. Drawing now reads one row at a time, skips unstyled
blank cells, and uses a direct write for regular ASCII and styled blanks.
Styled cells, Unicode, clipping, and selection still use the embedded terminal
state.

The final host protocol is v4. The version handshake and notification
subscription are mandatory at startup. If the side channel subsequently closes,
the window reports degraded updates and polls for the existing terminal until
the window reconnects.
If negotiation fails at startup, opening or creating a session retries it.
A window blocked by an older host retains the upgrade message and can open a
session as soon as the older host exits and a matched host starts.

### PTY results

Each comparison sampled 120 edits per path with a 120-column by 29-row Codex
PTY. The baseline used a matched v2 window and host with notifications. The
updated runs verified the matched v4 window and host and both sockets.

| Build | Standalone p50 / p95 / p99 / max (ms) | Tracr p50 / p95 / p99 / max (ms) | Added p95 (ms) |
| --- | ---: | ---: | ---: |
| Debug, before | 11.29 / 22.17 / 22.30 / 23.08 | 29.99 / 40.58 / 41.44 / 42.06 | +18.42 |
| Debug, after | 14.57 / 21.98 / 22.25 / 23.26 | 20.00 / 26.29 / 26.88 / 27.88 | +4.31 |
| Release, before | 11.46 / 22.05 / 22.69 / 23.57 | 13.66 / 24.93 / 25.22 / 25.46 | +2.88 |
| Release, after | 11.50 / 22.14 / 22.50 / 22.81 | 17.35 / 24.52 / 24.75 / 25.27 | +2.39 |

Both updated profiles meet the 5 ms p95 budget. The real Codex fixture also
verifies a rapid Unicode edit, cursor motion, Backspace, and paste outside
the timed samples.

### Ghostty results

The two composers used identical 152-column by 63-row Codex PTYs inside
1529 × 1362-pixel Ghostty windows. Each path sampled 30 insertions and
deletions. The 59.951 Hz display refresh took 16.68 ms.

| Build | Standalone p50 / p95 / max (ms) | Tracr p50 / p95 / max (ms) | Added p95 (ms) |
| --- | ---: | ---: | ---: |
| Debug | 64.19 / 81.17 / 82.07 | 65.59 / 82.55 / 82.56 | +1.38 |
| Release | 65.12 / 82.43 / 83.73 | 65.33 / 82.16 / 82.70 | −0.27 |

Both builds met the one-refresh p95 budget. No embedded sample exceeded
the standalone maximum by a refresh. After restarting Tracr, the user
resumed the affected session and confirmed that it felt responsive.

### Regression coverage

The Rust suite passed 475 tests with 10 ignored. Isolated PTY checks
passed for host upgrade and notification loss, startup diagnostics, focus,
and wheel scrolling through a resize. The transport fixture verifies
ordered input after a notification loss and confirms reattachment to the
same child PID with a fresh notification channel.

The longer `terminal_share_check.py` reached its final title-based reattach
assertion. The archived v2 build and the updated v4 build both failed that
same assertion after the picker displayed `Task first` for the remaining
session.

### Reproduce the comparison

Build both profiles, then run the measurements separately while the machine
is otherwise idle. The Ghostty benchmark needs Hyprland, `grim`, and `wtype`.
It opens and focuses disposable windows, verifies that both Codex PTYs have
the same dimensions, and compares the first visible matching glyph crop at
the display's active refresh rate. The visible measurement includes input
injection and compositor capture time for both paths.

```sh
cargo build --locked --offline
cargo build --locked --offline --release
codex_bin="$(command -v codex)"
python3 -B scripts/benchmark_input.py target/debug/tracr codex --codex "$codex_bin" --samples 120
python3 -B scripts/benchmark_input.py target/release/tracr codex --codex "$codex_bin" --samples 120
python3 -B scripts/benchmark_ghostty_composer.py target/debug/tracr "$codex_bin" --samples 30
python3 -B scripts/benchmark_ghostty_composer.py target/release/tracr "$codex_bin" --samples 30
```
