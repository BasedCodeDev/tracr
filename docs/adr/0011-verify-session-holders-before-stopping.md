# Verify session holders before stopping

## Context

An idle conversation can be absent from the shared Codex daemon while a
standalone Codex process still holds its writer lock. Tracr can keep hosting
that process after its last window closes. The Activity location marker
describes the visible window, so it cannot verify process ownership.

## Decision

Stop checks the selected conversation's runtime, writer lock, and Tracr
terminal. The terminal host rechecks the process group and affected
conversations before closing a managed terminal. When an older host omits
the process ID, Tracr can use the socket peer identity and exact writer lock
to verify a directly owned process for a single chat. A Linux pidfd pins that
process while Tracr rechecks ownership immediately before sending the signal.

Separate chats that must close together require a named review. Tracr uses
the Codex release path for external clients and leaves process control with
their owner. Stop verifies the resulting state and reports it on the
affected row during the same action.

## Consequences

Closing a managed terminal preserves the saved conversation. The row leaves
Activity after Tracr verifies release. An additional writer whose identity
cannot be established can still require a normal exit from inside Codex,
even when the selected chat is idle.
