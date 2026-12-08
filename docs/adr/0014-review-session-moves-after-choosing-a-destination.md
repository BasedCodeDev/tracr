# Review session moves after choosing a destination

## Context

Sessions and Git are scoped to the open workspace. A session can belong in
another project or a linked checkout outside that workspace. Recovery can also
start before a workspace opens.

## Decision

Share one destination picker between Move session and recovery when a
destination is needed. Group checkouts under their projects and allow direct
entry for other directories. Resolve relative paths from Tracr's launch
directory. A detached Git move must still select an eligible branch checkout
in the same repository, including when the path is entered directly.

Choosing a destination opens the existing relocation review. Keep the origin
and picker state so Back restores the selection and success returns to where
the move started. Managed children with a parent-derived destination go
directly to review. An interrupted relocation uses its journal destination.

## Consequences

Users can move between projects without opening a second workspace. The same
review and execution checks govern moves from either entry point. Navigation
and validation can fail before confirmation without moving a session.
