# Scope Sessions and Git to the open workspace

## Context

Showing sessions beneath the folder chooser made it difficult to tell whether
moving the cursor changed the active project. A session can also belong to a
linked checkout located outside the main checkout's directory.

## Decision

Projects changes workspace only when the user confirms a candidate. Direct
directory launch makes the same selection. In Git, resolve the nearest
enclosing checkout to its owning local repository. Keep the selected directory
as the default for checkout-specific actions. Outside Git, use the nearest
marked project or the explicitly opened folder.

Sessions and Git use this workspace until another is opened. Activity retains
its cross-project quick-launch scope. Each view identifies the session it
controls independently of the highlighted result and the agent's run status.

## Consequences

Moving through Projects preserves the current session and history scope.
Linked checkouts share one session list and repository history, including
checkouts elsewhere on disk. Independent clones and nested repositories keep
separate workspaces. Session creation and resumption retain checkout context.
