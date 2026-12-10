# Carry Kitty images through the terminal host

## Context

Codex sends preview pixels as Kitty graphics commands and draws the surrounding
labels as text. Tracr's terminal host sent windows a grid of text cells, which
left previews blank even when the outer terminal supported Kitty graphics.

## Decision

Store the direct PNG data and placements used by Codex alongside each hosted
terminal's text grid. Send placement updates to windows that request graphics.
Each window assigns its own image IDs and draws the visible placements after
painting the text frame. This keeps images within the Codex pane when users
switch sessions or cover the pane with Workspace or a dialog.

Advance the host protocol to version 8 so a new window detects an existing host
that cannot supply graphics. The older host keeps serving its sessions until
they finish and its windows close.

## Consequences

Codex previews can render in Tracr when it runs directly in Ghostty or Kitty.
This initial implementation supports the direct PNG commands used by Codex.
The host bounds image storage per session, and windows receive image data
when the graphics revision changes.
