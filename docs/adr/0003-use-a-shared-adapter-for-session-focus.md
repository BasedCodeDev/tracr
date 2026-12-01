# Use a shared adapter for session focus

## Context

Tracr already lets manual switching and Next attention navigate to a
session's controlling view. The TUI still constructed registrations and
checked their version, while the terminal host validated the payload for
Next attention. Adding platforms would spread further registration and
selection rules across those callers.

## Decision

Keep one focus interface for discovering a view's destination, checking
registration compatibility, and activating the destination. Select the
native adapter inside the focus layer. The adapter owns native identities,
payload validation, and focus confirmation. Tracr supplies the session
and view revalidation check. An adapter applies it before every
focus-changing operation.

The terminal host carries opaque registrations in its existing wire
format. It asks the focus layer to validate candidate payloads for Next
attention. The Actions menu keeps its existing envelope recognition
behavior. Tracr retains control of target selection, input ownership, and
fallbacks.

## Consequences

An adapter for another operating system can be implemented and selected in
the focus layer. Existing Hyprland and Herdr registrations and host
messages stay compatible. Each new native adapter needs exact destination
matching and activation confirmation. Native macOS and Windows focus
and terminal-host transport portability are separate work.

[Session focus adapter guide](../session-focus-adapters.md)
