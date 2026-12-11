# tracr 0.8.1 ? native Windows support

- Install or update the Windows x64 preview with the PowerShell command in the README. It verifies the executable and license notices before replacing an existing binary.
- Browse native Windows Codex sessions, launch hosted ConPTY terminals, and reconnect from another Tracr window.


- Keep coding sessions running across Tracr windows through a shared terminal host. Move to a session's existing window, swap sessions between views, or spectate without taking input control. Quitting a Tracr window keeps hosted sessions running; Stop session ends the selected session.
- Navigate a redesigned Workspace menu with Projects, Sessions, Activity, Git history, and working changes. Use configurable keyboard shortcuts, direct panel actions, mouse navigation, and clearer feedback while operations run.
- Inspect staged, modified, and untracked work alongside Git history. Select and copy branch names and commit hashes, browse checkout previews, and search or launch sessions with clearer project context.
- See live activity, finished turns, folder session counts, and the session controlled by the current window. Archive sessions and use improved stop/release actions for conversations and their attached chats.
- Move folders and conversation families with improved readiness checks, a redesigned destination picker, and support for compressed Codex history. Existing destination and ownership checks remain in force.
- Reduce startup and navigation overhead and inotify usage. Improve window focusing on Hyprland and within a supported attached local Herdr client.
- Render Codex image previews inside the coding terminal when running directly in Ghostty or Kitty.
- Correct Stop for managed clients connected to the shared Codex daemon, while preserving unrelated external writers. Release checkout-settings locks explicitly so forked terminal processes cannot keep them held.

Install or update:

```sh
curl -fsSL https://raw.githubusercontent.com/BasedCodeDev/tracr/main/install.sh | sh
```

Release assets include a native Windows x64 executable and static Linux x86_64 and ARM64 musl binaries. Install Codex separately.
This preview supports Windows and Linux. Installation
verifies SHA-256 checksums and replaces the executable without migrating session
history.

Verified with Codex CLI 0.177.0: legacy and paginated history, session creation and
resume, live status, shared-terminal input and Stop, conversation-family and folder
moves, idle release, search, and worktree discard.

This version requires terminal host protocol 8. If Tracr reports a host version
mismatch, finish sessions on the older host and close its windows, then reopen
Tracr with the new build. Existing running processes do not upgrade in place.

Window jumping supports Hyprland and one attached local Herdr client. Terminal
emulator tabs, Omarchy scratchpads, named Herdr servers, multiple attached Herdr
clients, and remote Herdr clients are outside this release's supported scope.

Folder moves require the same filesystem and a destination that does not exist.
Unsupported permission configurations, active work, and uncertain ownership can
block moves. Permanent deletion remains an explicitly confirmed operation.
