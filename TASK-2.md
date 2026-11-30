# Task 2 · Discover and focus Hyprland windows and Herdr panes

- Feature `switch-window-focus`
- Criteria AC-06, AC-07, AC-11
- Dependencies `[]`
- Status in progress

## Outcome

Build an isolated platform module to discover the current Tracr view's destination data and to focus an encoded destination. Keep the platform registration bounded and opaque for task 1. Hyprland must use an exact live window identity and handle Lua and legacy dispatch. Reject ambiguous or stale matches. Confirm focus through a readback. Support separate terminals across monitors and workspaces, including fullscreen. Integrate exact pane focus on one local Herdr TUI client and compose with Hyprland when needed. Explore reliable runtime window association using a per-view signal or other reliable evidence, including same-process terminal windows. Do not change desktop configuration. Record live evidence where available and distinguish mock checks from live coverage.

Q11 remains deferred.

## Shared edit areas

Standalone platform module and library module declaration.

## Acceptance checks

Run fixture tests for discovered, ambiguous, stale, and failed destinations with injected command and socket responses. Try a live same-workspace and cross-workspace spike with distinct windows and a single-client Herdr fixture when the desktop is reachable. Hand off the module contract.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-2` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-2`. Verify the starting tip from the coordinator record. Checks and landing pending.
