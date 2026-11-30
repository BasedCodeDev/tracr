# Task 7 · Verify integrated navigation on real desktop and Herdr

- Feature `switch-window-focus`
- Criteria AC-01, AC-02, AC-03, AC-04, AC-05, AC-06, AC-07, AC-08, AC-09, AC-10, AC-11, AC-12, AC-13, AC-14, AC-15, AC-16, AC-17, AC-18, AC-19, AC-20
- Dependencies `[5, 6]`
- Status done

## Outcome

Exercise the integrated feature using isolated synthetic Tracr sessions. Record exact focus and input through same desktop, ordinary workspace, monitor and fullscreen cases, and same-client Herdr panes across tabs and workspaces. Update the README's user-facing commands and Attention behavior. Keep fixture automation and evidence local to the repository workflow. Report concrete unavailable environment or hardware tests to the coordinator.

Q11 remains deferred.

## Shared edit areas

README and acceptance fixtures.

## Acceptance checks

Run relevant synthetic multiprocess PTY acceptance and direct live focus checks. Record every observable result and the environment details.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-7` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-7`. Verified starting tip `fdd1f1190aeb3805d29d3e1a04a9b6361c37b9e1`. Landed as `bf0048e36de91d5e0c0f80250f10d5505d1fbe21`.

## Integrated acceptance

- AC-01–05, AC-07 and AC-10. The TUI tests exercise keyboard and mouse
  search activation, sole-session folder activation, a picker over a live
  terminal, local reuse, exact destination validation, stale requests, source
  selection/scroll preservation, and spectator and failed-jump input
  ownership. The PTY browser, drawer, focus, and mouse checks passed.
- AC-08–09 and AC-12–14. Shared-host and TUI tests exercise empty and
  two-session swaps, stale swaps, live terminal output and control, an open
  review and pending Stop confirmation, and one continuing preview process.
  The checkout-preview PTY check passed.
- AC-15–20. Host and TUI tests exercise three controlling views, ordering,
  cycle sharing, exclusion of detached and stale views, fresh waiting items,
  and acknowledgement across a swap. The legacy Attention PTY check passed
  with explicit F5 review and no automatic jump on reply or new readiness.
  Live cross-workspace and cross-pane coverage is recorded at landing.
- AC-06 and AC-11. The coordinator owns actual desktop acceptance with the
  Hyprland and Herdr adapters and will attach exact-tip evidence at landing.

The README now describes the session opening rules, explicit routing,
spectator controls, Swap Here with review and Stop transfer, and the scope of
each platform adapter. The PTY runtime prefix was shortened because Codex
probes the canonical Unix socket path. Search dismissal clears the transient
resume error while retaining the Search dialog on successful hosted jumps.
The archived-search PTY comparison passed on the baseline binary, failed on
the feature before dismissal was repaired, and then passed on the rebuilt
Task 7 binary.

### Commands and outcomes

The task used canonical scratch under the worktree with isolated XDG paths.
`TRACR_DEV_CONTROL`, `HYPRLAND_INSTANCE_SIGNATURE`, and `HERDR_ENV` were removed
from the verification environment. The full command was:

```sh
env -u TRACR_DEV_CONTROL -u HYPRLAND_INSTANCE_SIGNATURE -u HERDR_ENV \
  TMPDIR="$PWD/.tmp/t" GIT_CEILING_DIRECTORIES="$PWD/.tmp" \
  XDG_STATE_HOME="$PWD/.tmp/state" XDG_CACHE_HOME="$PWD/.tmp/cache" \
  XDG_CONFIG_HOME="$PWD/.tmp/config" XDG_RUNTIME_DIR="$PWD/.tmp/runtime" \
  PYTHONDONTWRITEBYTECODE=1 CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4 \
  CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 scripts/check.sh --offline
```

The offline run passed formatting, build, strict Clippy, 509 Rust tests with
10 ignored, and 61 Python tests. The PTY gate had independent failures,
described below. The full Rust stage ran before the Search dismissal repair.
The rebuilt tree passed `python tests/fixtures/app-server/browse_check.py
target/debug/tracr`, 10 focused tests via `cargo test --locked --offline --lib
session_navigation -- --test-threads=4`, `cargo clippy --all-targets --locked
--offline -- -D warnings`, `cargo fmt --check`, and `git diff --check`.

The shared-terminal PTY fixture exposed an earlier regression when opening a
hosted terminal identified by a truncated Codex title. It stopped at line 291
with “This terminal now displays a different session.” The older baseline
failed later in the same fixture at line 310 during picker title cleanup.
The truncated-title repair is tracked in Task 3. The baseline also failed
Git lifecycle, Git sessions, inline resize, session release, worktree
creation, worktree overlay, and worktree discard. The idle-release fixture
asserts full paths that the fixed-width dialog clips under this long canonical
scratch path. That assertion fails identically on the baseline binary with
the same scratch configuration.


### Coordinator verification

On the rebased Task 7 tip, formatting, strict all-target Clippy, 10 navigation
tests, the archived-search PTY fixture and the explicit Attention PTY fixture
passed again. A shorter canonical temporary directory let the baseline idle
release assertion display complete paths and pass.

The integrated desktop runs on Hyprland 0.56.2 and Foot verified focus and
keyboard delivery on the same workspace, in fullscreen across workspaces,
and across monitors. Next attention reached the existing waiting terminal.
Spectating preserved the original input controller when Enter was pressed,
while new PTY output appeared in both views. An empty view received the
running session and its pending Stop confirmation on swap. On Herdr 0.9.5,
both default activation and Next attention focused the outer Hyprland
window and selected the exact workspace, tab, and split pane. The next
keyboard input reached the existing session. All fixtures were disposable.
