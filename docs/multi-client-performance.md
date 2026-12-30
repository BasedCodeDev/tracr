# Performance across Tracr windows

Linux windows use advisory locks under `$XDG_RUNTIME_DIR/tracr-observers`.
Both directories must be private and owned by the current user. Other
platforms and unavailable runtime storage keep local observers.

* One window polls each matching Codex binary, home and source ID for live
  sessions. A separate election covers standalone rollout scans.
* Capture coordinates by state directory and session key. Launchers still
  supply their own first-turn evidence. Catch-up uses the configured source set.
* Matching worktree target sets share the status queue and checkout watches.
  Followers signal explicit refreshes and check status every 200 ms. Different
  inventories can still overlap. Active Git view subscriptions stay local.
  Concurrent read-only Git discovery can share a result for the same path.

Snapshots can include session titles, paths and Git state. Writers replace
files atomically. Readers check the full key, age and 8 MiB size limit.
Stale or invalid results allow local work. Missing initial results have a
bounded wait. Owners remove snapshots at orderly shutdown. Empty lock files
stay in place to preserve lock identity. After a crash the next owner clears
the old snapshot, and the OS releases locks on process exit.

## Reproduce on Linux

Run from the worktree root with a debug build. The scripts use disposable
fixtures inside `.tmp`. The check runner includes the one- and four-window
cases and navigation. Add 19 windows to exercise the original client count.

```sh
cargo build --locked
python3 scripts/benchmark_clients.py target/debug/tracr --clients 1 4 19 --seconds 6
python3 scripts/benchmark_input.py target/debug/tracr browser --count 2000 --samples 20 --navigation-only
cargo test --lib cached_scroll_render_cost -- --ignored --nocapture
```

The multi-client check opens 120×30 PTYs sequentially with 200 fixture
sessions and 256 checkout directories. Startup ends when the Sessions view
shows the first task. After a three-second settling period, the check samples
unfocused Tracr processes via `/proc`. RSS sums shared pages repeatedly,
read volume counts logical reads, and CPU excludes helper processes.
The check requires a single live owner, one large watch set, continuing
polls within the expected cadence and takeover after owner exit. Resource
and latency values are diagnostic because host contention varies.

### Debug sample on 30 December 2026

| Windows | Sessions visible p50 / p95 ms | CPU cores | RSS MiB | Reads MiB/s | Watches | Live polls |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1419 / 1419 | 0.005 | 35.2 | 0.01 | 270 | 3 |
| 4 | 532 / 1071 | 0.013 | 141.2 | 0.02 | 294 | 3 |
| 19 | 543 / 1002 | 0.061 | 667.1 | 0.05 | 414 | 3 |

Both multi-window runs passed takeover. The single-window startup figure is
one observation. These synthetic cases cannot establish the CPU savings on
the original user's workload or explain Godot's readiness timeouts.

In a separate 2,000-session navigation probe, median / p95 went from
89.9 / 161.9 ms to 27.7 / 82.7 ms. A second optimized sample measured
34.9 / 74.1 ms. Both exceed the 30 ms p95 target. Cached scrolling of the
30,000-row Git graph took 5.50–8.06 seconds per 1,000 frames across nine
samples, compared with 133.15 seconds for the initial baseline sample.
Repeat on a quiet host and in release mode before setting timing gates.
