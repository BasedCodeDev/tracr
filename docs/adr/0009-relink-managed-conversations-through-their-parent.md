# Relink managed conversations through their parent

## Context

Codex can keep a spawned conversation loaded after its worktree disappears. The general saved-session listing can omit children that are still reachable through a parent. Moving the parent alone can leave those children pointing at the retired checkout.

## Decision

Use native parent and attachment relationships to review the selected conversation and its saved descendants together. A directly selected child uses its immediate parent’s folder. Children in a separate accessible checkout keep it. For each move, show the affected folders and the exact work that needs stopping in one confirmation.

Move parents first. A loaded standalone conversation moves through its owning daemon. For a managed child, stop the approved work and temporarily archive the child when needed to release its writer. A spawned child inherits the loaded parent’s folder on resume. An attached side chat receives the destination and workspace root explicitly. Record each operation before the native mutation and verify the saved identity, destination and archive state on readback.

## Consequences

Relinking preserves conversation IDs and history. Checking the reviewed work again prevents an earlier confirmation from stopping a newly started turn or command. The workspace can recover an interrupted move using its journal and the native state. Archived parents return to the archive after their descendants finish.
