# Continue the focused-view-folder feature

Implement the Tracr support and desktop shortcut described below. This branch starts at local main commit `71944f5`. Work so far consists of investigation and this handoff. The current desktop binding is already installed.

## User-visible behavior

When the user presses Super + backslash in a Tracr window displaying a Codex session, open a fresh Tracr browser with that session’s recorded working directory selected. For example, a terminal started in project A can display a Codex session in Seb.SysAdmin. The shortcut should then open Seb.SysAdmin. Preserve the exact subdirectory or linked worktree. When Tracr’s Workspace menu is visible, use its selected concrete folder.

Each window has independent context. If the focused window has no usable Tracr folder, use the ordinary Super + Return directory lookup and its home-directory fallback.

## Implementation starting points

- Tracr already registers terminal views with the shared host. Inspect `src/terminal_host.rs` (registered views and display publication), `src/session_focus.rs` (Hyprland instance and stable window ID), and the post-draw publication in `src/tui.rs`. The existing discovery code in `src/tui/session_navigation.rs` skips registration when no terminal is displayed. Cover a fresh Workspace-only view too.
- Publish the effective folder with the view as the displayed session, selection, or menu visibility changes. Reuse Tracr’s existing path representation and IPC conventions. Account for view swaps, disconnects, and compatibility with already-running hosts.
- Add a read-only `tracr view-folder --window <stable-id>` query against the running host. Match the current Hyprland instance and a unique live view. Return the folder on success and no path for absent, stale, or ambiguous views. Avoid using the global last-visited folder as a proxy.
- Update the existing Super + backslash binding in `~/.config/hypr/bindings.lua`. It currently captures the focused window PID and runs `omarchy-launch-terminal` with the installed Tracr launcher. Capture the stable window ID and PID before opening the new window. Use the query result or the existing Omarchy terminal-directory fallback. Pass the directory safely, including spaces, and launch `tracr .` in it so the explicit path overrides saved browser state.
- The installed `~/.cargo/bin/tracr` delegates to `~/Projects/Based.Tracr/dev.sh` on main. Exercise the feature using the worktree build before wiring the live shortcut to a binary that supports the query. Follow the local BasedGit workflow for development and obtain a merge request before merging.

## Acceptance checks

1. Open two Tracr windows displaying sessions in different folders. Navigate one from A to B. Invoke the shortcut from each window and verify each new browser selects its source view’s folder.
2. With a session in B, select C in Workspace. Check the shortcut opens C while Workspace is visible and B after returning to the session. Also check a new Workspace with no attached terminal.
3. Cover a linked worktree or subdirectory with spaces, a plain terminal, and a closed or ambiguous view. Check the fallback matches Super + Return.
4. Add targeted tests for folder selection and host lookup. Run the relevant Tracr checks. Reload Hyprland, check config errors, and verify the shortcut in the live desktop.

## Desktop installation after merge

The shortcut helper lives in `scripts/open-view-folder.sh`. After the installed
launcher supports `view-folder`, replace the existing binding with this callback.
Hyprland exposes the stable ID as a Lua integer and uses hexadecimal on its IPC.

```lua
o.bind("SUPER + backslash", "Open Tracr in current directory", function()
  local window = hl.get_active_window()
  local id = window and window.stable_id and string.format("%x", window.stable_id) or ""
  local pid = window and window.pid and tostring(window.pid) or ""
  hl.exec_cmd(string.format("/home/seb/Projects/Based.Tracr/scripts/open-view-folder.sh '%s' '%s'", id, pid))
end)
```
