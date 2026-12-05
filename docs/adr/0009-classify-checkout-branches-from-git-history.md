# Classify checkout branches from Git history

## Context

Activity and Folders show whether a checkout is on the default branch or whether its work has landed there. A newly created feature branch can point at the same commit as the default branch before any work has landed.

## Decision

Classify each named checkout during background Git inventory refresh. Use the resolved default ref to identify the default branch itself. For another branch, classify its tip as merged when the default branch contains it through side history and it falls outside the default branch’s first-parent history. Share the cached classification between views.

## Consequences

Fresh branches and ambiguous fast-forwards display as open. Squash-equivalent changes alone provide insufficient evidence of integration. A new feature commit can return a merged branch to open status. Both views can draw from the same snapshot without running Git during rendering.
