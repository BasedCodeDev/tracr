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
