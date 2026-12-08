# Session focus adapters

Tracr resolves the session, identifies the view that owns its input, and
decides how to handle a failed switch. The focus adapter discovers and
activates the terminal window or pane for that view. The Workspace menu
and manual navigation call the same focus interface.

Add a native adapter in `src/session_focus.rs` or a submodule. Implement
`FocusAdapter` and select it for the corresponding target in
`native_adapter`. Keep native window identities, environment probes, and
focus commands in that adapter. The session UI and the host's routing
policy use the same interface for every target.

- **Discovery.** Return a serialized payload that identifies the current
  terminal precisely. Use platform and instance identity as needed to reject
  registrations from another desktop session or a replaced terminal.
- **Registration.** Use an adapter-defined payload version and validate
  it before use. `supports_payload` checks the payload without contacting the live desktop.
  Preserve the host's
  `{version, payload}` envelope and the existing Linux version and payload
  when maintaining compatibility. The envelope allows up to 4096 payload
  bytes. The Linux adapter applies its existing 1024-byte limit.
- **Activation.** Validate the payload and the live destination. Ask the
  caller to revalidate the session and controlling view immediately before
  each focus-changing operation, including any retries or multi-step pane
  and window selection. Return `FocusError::Stale` if that check fails.
  Confirm that the platform focused the intended destination before
  returning success. Report unsupported or ambiguous identities and
  unconfirmed focus through `FocusError` so Tracr can keep its current
  fallback and ownership behavior.

Run `cargo test --lib session_focus`, `cargo test --lib session_navigation`,
and `cargo test --lib terminal_host` from the repository root. The alternate
test adapter exercises cross-window switching without a compositor.
For a native implementation, also exercise the real platform with two
live Tracr views, stale and unreachable destinations, and input ownership
after a successful switch or read-only fallback.

For interactive switching on Hyprland, the Linux adapter writes a temporary
random marker to the terminal, requires a unique exact match in Hyprland, then
restores the previous title. It uses the compositor's stable ID to focus the
registered window after the title changes. For a local Herdr client, it probes
the outer terminal and verifies the attachment and pane identities. The
`session-window` CLI requires native ownership proof and does not report
windows discovered through title markers.
