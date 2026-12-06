# Route hosted sessions through their controlling views

> Update: title-marker window discovery has been removed. The current Linux adapter reports discovery unavailable until an exact native terminal-to-window association is available; existing ownership safeguards and fallback behavior remain in force.

## Context

Tracr's shared terminal host preserves running sessions across windows. A
second window opening a running session could acquire input even while the
original window still displayed it. The Attention router selected sessions
and opened them in the requesting view, so it could not visit a session in
its existing desktop location.

## Decision

Let the terminal host track each registered view's displayed session, live
input controller, and platform registration. Resolve navigation against that
registry and revalidate the requested session, view generation, and
controller before focusing. Keep desktop and multiplexer identity and
activation behind adapters. The Hyprland adapter resolves an exact window
with a temporary terminal title marker and keeps its compositor-provided
stable ID. Discovery gives transient compositor failures a limited retry
window and restores the original title after a probe. The Herdr adapter adds
a pane identity and activates the enclosing window when applicable. Its
initial scope is one attached local client.

Use a single host operation to exchange view assignments and input ownership.
Keep PTYs and running Attention preview processes in the host so review
state, output and Stop confirmations can follow the session. Select
attention items in the same host, with visits keyed by session and event
and acknowledgements keyed by session and completed turn.

Session rows use the same destination selection as activation. The host includes
the terminals that would focus another view in its catalog poll, so drawing
a row requires no host request. With an older v7 host that omits this field,
the client periodically looks up eligible terminals and caches the results.
An explicitly empty set from an updated host needs no further lookup.

## Consequences

Keyboard and mouse activation can focus the existing controlling view
without moving its PTY or changing the requesting view's list position.
Desktop integrations can be added without changing how Tracr resolves a
session or selects its next attention item. This requires a compatible
terminal-host protocol across participating views. When a destination
disappears, Tracr can reattach locally to the surviving terminal. A focus
failure for a live controller preserves its ownership and offers a
read-only local view.

Exact attention event identity depends on evidence from the provider.
Tracr uses observable state transitions or native request identities.
Consecutive waiting requests with identical passive flags and no observable
transition share the same identity.

Availability of Swap Here and Spectate here when the platform cannot focus
a known controlling view remains deferred.
