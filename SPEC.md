# Portable session switching

Feature branch `session-switch-platform` targets local `main` in Based.Tracr. The starting revision is `4c1def3`.

Status: verified for local closeout.

The user authorized the complete design by invoking `based:based-code` in response to the final approval request.

## User problem

Tracr should be able to focus a session on a new desktop platform without changing the UI actions that request the switch.

## Current behavior

Manual navigation and Next Attention share a path for focusing the view that controls a hosted session. The TUI currently constructs versioned platform registrations and checks the outer version before it requests focus. The terminal host asks the focus module to check the registration schema when building the Next Attention candidate set. The existing shared focus entry points branch directly on the target OS. Linux identifies and activates Hyprland windows and Herdr panes. The focus module reports unsupported on other targets. The shared terminal host separately uses Unix sockets.

## Acceptance criteria

- **AC-1.** A manual switch and a Next Attention switch can use the same platform-neutral interface. Platform-specific window and pane identities stay outside UI code.
- **AC-2.** The existing Linux implementation preserves window and pane focus, destination revalidation, input ownership, and current behavior when a destination is unreachable.
- **AC-3.** Without a running compositor, a second test adapter drives both manual switching and Next attention through success, a stale destination, and an activation failure. Both routes retain their existing fallback behavior and preserve input ownership on failure.
- **AC-4.** A new native adapter can be registered through the focus layer's platform selection. Manual navigation, Next attention, and the terminal host use the same interface without inspecting platform identities or registration versions. Existing Linux registrations and the terminal-host wire format stay compatible.
- **AC-5.** A short maintainer guide describes the adapter contract, platform selection, compatible registrations, destination revalidation, focus confirmation, and the shared tests to run.

## Approved design

- **Q1.** Migrate Linux to the platform adapter first. Native macOS and Windows adapters are follow-up work. Verify extensibility with a test adapter.
- **Q2.** Tracr resolves which session to visit, assigns input control, and owns fallback behavior. The platform adapter discovers, validates, and activates an opaque registered window or pane. Manual navigation and Next Attention share that activation interface. Preserve current Swap Here, Spectate here, and unsupported or unreachable destination behavior.
- **Q3.** The focus layer chooses the adapter and determines registration compatibility. Adding a native adapter requires its implementation and platform-selection wiring. The terminal host carries opaque registrations and uses the shared compatibility check when routing.
- **Q4.** A second test adapter exercises manual switching and Next attention without a compositor, including stale destinations and activation failures.
- **Q5.** Include a maintainer guide covering adapter registration, implementation duties, and shared tests for a future macOS or Windows adapter.

## Design rationale

Keep choosing the session and controlling its input in Tracr. Put window and
pane discovery, registration encoding and validation, activation, and focus
confirmation behind the platform boundary. This allows each platform to
choose how to identify and focus a destination. The caller still provides
the check that the session and view are current. That check must run
immediately before each focus-changing operation, including both operations
when Herdr and Hyprland are involved.

Preserve the existing Linux registration payload and terminal-host wire
format. Native macOS and Windows adapters, whole-application portability,
and changes to session navigation policy are outside this feature. The
previously held decision about Swap Here and Spectate here on unsupported
platforms remains deferred.

## Deferred decision

- **Q11 (original session navigation spec).** Whether Swap Here and Spectate here should remain available when the controlling view is known and its platform cannot focus it.

## Integrated verification

Reviewed clean feature tip `d8481e868a050b4a50506571f3ce7599430145bc`
against local `main` at `4c1def31420e799ef4d7357f1435a7786af51d87`.

| Criterion | Evidence |
|---|---|
| AC-1 | Manual open and Next attention use the same focus call. The UI carries registrations without reading native identities or versions. |
| AC-2 | The Linux fixtures cover exact Hyprland and Herdr identity, confirmation, and revalidation before dispatch. Live manual and Next attention requests focused the exact Foot window on another workspace. The next key reached the running session. |
| AC-3 | The alternate adapter runs both production routing paths through successful activation, a host view change after selection, and unconfirmed activation. Existing fallback and input ownership checks passed. |
| AC-4 | The host wire fixture compares the existing Linux payload and registration bytes. Mixed previous and refactored binaries shared a real host and focused the owning window in both launch orders. Adapter selection and compatibility remain in the focus layer. |
| AC-5 | The maintainer guide documents discovery, registration, activation and revalidation, and which shared checks to run. |

Format, build, strict all-target Clippy, 515 Rust tests, and 61
Python tests passed. Ten Rust tests were ignored by the existing suite.
The offline runner passed 34 of 42 stages on both the baseline and the
feature. The other eight PTY checks failed at the same assertions on
both trees. Those checks covered Git lifecycle, Git sessions, inline
resize, the terminal-sharing picker title, session release, and worktree
creation, overlay, and discard. The feature met its acceptance criteria.

Short canonical temporary directories kept fixture sockets within the
Unix path limit and made the baseline comparison reproducible.
The live Hyprland fixtures waited for the target to register before
sending input, then restored the original desktop focus.
