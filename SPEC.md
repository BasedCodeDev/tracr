# Portable session switching

Feature branch `session-switch-platform` targets local `main` in Based.Tracr. The starting revision is `4c1def3`.

Status: approved and ready for task breakdown.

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
