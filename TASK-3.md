# Task 3 · Route session activation and expose read-only viewing

- Feature `switch-window-focus`
- Criteria AC-01, AC-02, AC-03, AC-04, AC-05, AC-07, AC-10
- Dependencies `[1, 2]`
- Status done

## Outcome

Wire all normal session activation paths through the shared host and platform navigation contracts. Publish meaningful visible-session state and handle current, stale, unreachable and external sessions per spec. Preserve local preview activation and source browser state. Add Move to and Spectate here actions, and View here on a failed direct jump. Spectators can read, scroll and copy without taking control on Enter. Expose an action entry point for task 4's Swap Here.

Q11 remains deferred.

## Shared edit areas

TUI navigation, bindings and mouse, host attachment protocol and manager.

## Acceptance checks

Exercise keyboard and mouse routes from folders, sessions, worktrees, search and picker, automatic sole-session open, and F5. Use two views to confirm focus-only success retains ownership and a failed jump can offer a read-only view.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-3` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-3`. Verified starting tip `8993ad75b238450b6a58693c6b1569ec57c7694c`. Integration target `switch-window-focus`.

- `env -u TRACR_DEV_CONTROL cargo test --locked --offline --target-dir .tmp/task-3-target --lib --test browsing --test search -- --test-threads=4 --quiet` passed 339 library tests with 4 ignored, 44 browsing tests, and 3 search tests with 1 ignored.
- The two-view tests exercised real terminal-host command sockets and a synthetic PTY. They covered a focus-only success fixture, concurrent launch reuse, keyboard and mouse Search, Move to in the picker, actual terminal display under a picker, Spectate here and View here preserving control on Enter, and View here taking input after the other display cleared. Live compositor and Herdr evidence is recorded in Task 2.
- `env -u TRACR_DEV_CONTROL cargo clippy --locked --offline --target-dir .tmp/task-3-target --lib --no-deps` passed with two existing Git list rendering warnings. Rustfmt on the changed Rust files and `git diff --check` passed.
- Landed 523711648a455624de642f58d69dab816f39012f after 350 library, 44 browsing and 3 search tests passed again, with 5 ignored. The rebased binary moved keyboard focus from a disposable Tracr Open sessions picker to an existing fullscreen Tracr window on another Hyprland workspace. The following keystroke produced output in the selected session. Both fixture windows and their isolated host were cleaned up.
- Attempt 2 assigned to `based-task/switch-window-focus/task-3-retry-2` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-3-retry-2`. Reopened AC-02, AC-06, and AC-07 on an intermittent live startup failure. In the disposable Hyprland and Foot fixture, the target was shown with the exact active controller but the host destination had no platform registration. An earlier repetition had attached locally. Resolve the startup timing and keep exact window matching. Rerun repeated startup and live focus, including the case where capture is unavailable on the first attempt. The prior implementation remains landed.

- Attempt 2 captures the platform after the first frame. If the compositor has yet to report the exact mapped window, Tracr retries once when it draws the first hosted session, before publishing that display. The host keeps the same view and controller while updating the platform registration.
- `env -u TRACR_DEV_CONTROL CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked --offline --target-dir .tmp/task-3-target --lib --test browsing --test search -- --test-threads=4 --quiet` passed 359 library tests, 44 browsing tests and 3 search tests, with 5 ignored. The new checks exercise an absent and then unmapped exact title marker, a successful retry at the first hosted session, and unsupported environments that skip the retry. Rustfmt on the changed Rust files and `git diff --check` passed.
- Five unmodified Foot fixture runs and one fault-injected run passed. The fault-injected fixture shim suppressed only the first exact Hyprland title marker, and the session registered successfully when drawn. Each run focused the existing session and sent keyboard input on the same workspace, in fullscreen on another workspace, and on another monitor. A separate Foot run verified that Swap Here transfers the pending Stop session dialog. The Herdr fixture reached the exact workspace, tab and pane and sent input to the existing session. The fixtures restored the previously focused window and removed their disposable windows and hosts.
- Attempt 2 landed 44d3d99bc70bd0ea4d5f1ff960d5ddf126dd1658 after the coordinator reran the two focused registration tests on the verified tip.

- Attempt 3 assigned to `based-task/switch-window-focus/task-3-retry-3` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-3-retry-3`. Integrated acceptance reopened AC-01, AC-03 and AC-07. The multiprocess terminal sharing fixture reaches a hosted session whose title reports a shortened native thread ID. The TUI resolves it to the full key, but the host rejects OpenExisting because it lacks the TUI's title resolver. Use live provider/source/thread evidence to restore valid activation and keep exact or stale session protection. A destination snapshot must invalidate when a terminal's observed conversation changes, even if no exact key was available. Preserve both earlier landings and rerun the multiprocess fixture.

- Attempt 3 restores navigation when older Codex versions report a shortened title. The host corroborates the full ID selected by Tracr with the current title prefix and its provider and Codex home, and preserves full-key equality when an exact key exists. Stop and Attention keep exact identity checks. Destination snapshots, navigation menu actions, and the **View here** fallback carry the host conversation revision so a selected PTY that has switched conversations cannot silently open a different session.
- `env -u TRACR_DEV_CONTROL CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 TMPDIR="$PWD/.tmp/t" GIT_CEILING_DIRECTORIES="$PWD/.tmp" cargo test --locked --offline --target-dir .tmp/target -j 6 --lib --test browsing --test search --test live_status -- --test-threads=4 --quiet` passed 414 tests with 5 ignored. The new host test exercises a real PTY with shortened title updates, wrong providers and homes, stale snapshots after the terminal switches, and a return to the original title.
- Offline build, changed-file rustfmt, and `git diff --check` passed. All-target Clippy completed with the three existing TUI warnings that Task 7 addresses.
- The unmodified multiprocess `terminal_share_check.py` fixture passed the original failure at line 291 and verified live title updates, the switch to a third session, and rejection of the stale title response. It then reached the same pre-existing line 310 failure observed on main: after the first terminal exited, the picker showed `Open · Task first` in place of the remaining session's title.

- Attempt 3 landed `9eee0e2eef9ac2fae2d00b80f5e2c3cd54953ed8` after 414 focused tests passed again with five ignored, and offline build, format, strict all-target Clippy and the committed diff check passed.

- Attempt 4 assigned to `based-task/switch-window-focus/task-3-retry-4` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-3-retry-4`. Final live acceptance reproduced an intermittent Hyprland registration failure. A disposable Foot view had published its correctly controlled and displayed terminal, but its exact platform destination remained absent throughout the fixture's readiness wait. Inspect the adapter capture failure to distinguish real registration loss from fixture races. Use bounded, supported-environment retries as needed and preserve precise identity checks. Rerun both low-load and integrated-load live cases.

- Attempt 4 keeps the unique terminal marker active through recoverable Hyprland query failures and through an exact match temporarily reported as hidden or unmapped. The adapter still rejects ambiguous matches, scratchpads, and windows without a valid stable identifier. Each probe retains the 300 ms polling deadline and restores the terminal title.
- Discovery starts when a hosted session is drawn. Up to four probes are scheduled per view, with 150 ms between attempts and an idle redraw to retry even when no new input or output arrives. Browser-only frames do not probe. Hiding the hosted session pauses retry scheduling, and unsupported or ambiguous results stop it.
- The offline binary build, eight session-focus tests, twelve session-navigation tests, strict all-target Clippy, `cargo fmt --check`, and `git diff --check` passed. Rust checks used `--locked --offline --target-dir .tmp/target`, isolated `TMPDIR` and `GIT_CEILING_DIRECTORIES`, and cleared desktop-specific and development-control variables. Tests exercise incomplete IPC replies, late mapping and visibility, exact marker/title restoration, idle recovery with the same controller, and bounded retries. The coordinator verified seven disposable live scenarios using this build, including recovery from 420 ms of failed Hyprland client queries followed by a transient hidden exact match. The prior binary left the destination unregistered under that injection.

- Attempt 4 landed `4ff52af0af0af20c9b86ad2f3dea3f6a66e7ae2b`. Verification used the exact rebased source and all seven live scenarios passed. The simulated compositor outage and temporarily hidden exact marker left the previous build permanently unregistered. The repaired build recovered before selecting the session and moved focus across the same workspace, into fullscreen on another workspace, and to another monitor.

## Handoff

- Task 4 can add its Actions entry between Move to and Spectate here in `session_navigation::menu_entries`. A menu entry retains the exact host destination snapshot. `session_navigation::manager_display` reads the session rendered by the current view, including a terminal underneath the picker.
- Task 6 can call `session_navigation::focus_session_destination` with its item eligibility check. The function checks the versioned platform payload and revalidates the exact host destination before each focus dispatch. It returns the focus result for the caller to handle.
