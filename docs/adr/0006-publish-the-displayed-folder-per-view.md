# Publish the displayed folder per view

## Context

A Tracr window can display a Codex conversation whose recorded directory
differs from the terminal's working directory. Opening Workspace can change
which folder the user sees while the same terminal remains attached.

## Decision

Publish the effective folder with the rendered view over the existing host
connection. Resolve a shortcut by matching the invoking Hyprland instance and
stable window ID to one connected view. Use the session's recorded directory
while displaying a known conversation and the selected concrete folder in
Workspace. Invalidate the published folder during a view swap.

## Consequences

Each window can follow navigation independently, including in linked worktrees.
Older hosts and ambiguous registrations yield an empty lookup, allowing
the desktop launcher to use its ordinary terminal-directory fallback.
