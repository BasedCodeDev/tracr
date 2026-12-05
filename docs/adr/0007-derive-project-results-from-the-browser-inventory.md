# Derive project results from the browser inventory

## Context

The Folders tree contains session directories, linked worktrees and ordinary
ancestors. Its visible rows depend on expansion and zoom. A user searching
for a project needs to find its root from anywhere in that tree.

## Decision

Build project results from the browser's repository inventory and session
catalog. Group each local repository under its primary checkout. Outside Git,
use each eligible session's exact working directory. Read remote names during
background Git discovery so typing can match names and local aliases in memory.
Keep the query and highlighted result in the view until the user selects a root.

## Consequences

Two local clones remain independently selectable. A linked worktree shares
its repository's result, and a session in a non-Git subdirectory identifies
that directory as a workspace. Clearing the filter restores the tree selection.
