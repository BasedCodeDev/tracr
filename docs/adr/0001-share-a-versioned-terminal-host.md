# Share a versioned terminal host

## Context

Tracr windows share a local host so an embedded Codex session can outlive a
window and be reattached. A window could connect to an older host that lacked
output notifications. That connection fell back to polling and added roughly
40 ms to the synthetic input path. Matching hosts still spent measurable time
transferring and painting the full screen after ordinary Codex edits.

## Decision

Keep one shared host. Require the current protocol and a display notification
subscription when a window first connects. If an older host is still serving
sessions, let it exit normally after its sessions and windows close. Opening
or creating a session retries a failed startup handshake in the same window.

The host owns the PTY and its screen state. Windows report their live row
revisions and scrollback position. The host returns changed rows and missing
history, so each window can update at its own pace. A lost notification
channel after a successful connection leaves the command connection usable
and temporarily switches that window to polling with a visible warning.

## Consequences

Compatible windows can share and reattach to the same terminal. A protocol
upgrade may briefly block a newer window while older sessions finish. A
window whose command connection was lost must reopen before it can use
terminal IDs from a replacement host.

[Input latency measurements](../input-latency-benchmark.md)
