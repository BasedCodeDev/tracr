# Mouse input branch plan

**Branch** `mouse-input`

The goal is to open the drawer, find a folder, launch a session, inspect a
commit, and complete or cancel a dialog with the mouse. Text entry still uses
the keyboard. The wheel scrolls the surface under the pointer, and visible
dividers and scrollbar thumbs can be dragged.

## Implementation reference

The installed herdr 0.9.5 resolves pointer coordinates against the regions
drawn for rows, controls, and panes. Its overlays handle their own input, and
each drag retains its original target and grab position. These choices let a
user scroll one pane while typing in another or finish a drag outside its
starting region. [herdr mouse dispatcher](https://github.com/herdrdev/herdr/blob/v0.9.5/src/client/shell/mouse.rs)

Tracr captures mouse reports for the lifetime of the interactive TUI. The
router resolves a pointer location against the last completed draw. Sessions
rows expose their identities for the browsing milestone. Embedded terminals
handle child forwarding, scrollback, and text selection.
[Mouse router](../src/tui/mouse.rs) · [Terminal mouse handling](../src/inline_terminal.rs)

## Implementation checklist

- [x] **Capture and route events.** Enable mouse capture throughout the
  interactive TUI and restore the outer terminal on exit or handoff. Publish
  visible regions and stable target identities with each completed frame.
  Give the topmost dialog first access to input, then an active drag, then
  the control under the pointer. Cancel gestures on focus loss, layout
  replacement, or target removal. Passive movement leaves keyboard focus and
  Attention mode alone.
- [x] **Connect browsing and actions.** Single-click to focus and select,
  click a folder disclosure to expand or collapse, and double-click the same
  row to invoke its Enter action. Right-click an item to open its Actions
  menu. Cover Sessions, Folders, Git history, search results, pickers, commit
  tabs, and preview controls. Provide visible entry points for the drawer
  and Actions menu. Reuse existing commands, availability checks, and
  confirmations.
- [x] **Connect dialogs and scrollbars.** Make fields, choices, menu entries,
  and buttons clickable. Keep confirmations open on outside clicks. Scroll
  the hovered viewport while preserving keyboard focus. Support track clicks
  and thumb drags, using rendered-line offsets for wrapped text and keeping
  the thumb under its original grab point.
- [x] **Integrate embedded terminals.** Route gestures inside live terminals
  through their existing handler, including release outside the pane.
  Preserve child-app forwarding, Shift-selection, scrollback, and the
  click-to-open action on session previews. Support a visible live terminal
  beside the drawer.
- [x] **Resize visible splits.** Make the drawer/main, Folders/Git, and
  expanded Git history/detail boundaries draggable when both regions are
  visible. Start with current dimensions and clamp the split to keep both
  regions usable. Remember proportions for the run across toggles and
  compact layouts. Update child terminal dimensions and click targets as
  the boundary moves.

## Acceptance checklist

- [x] Complete the goal workflow from startup using the keyboard only for
  text entry. Check disabled actions and destructive confirmations through
  both input paths.
- [x] Exercise wide and compact layouts, wrapped and scrolled rows, and
  overlapping dialogs. Refresh or reorder a list between drawing and
  clicking and verify the click cannot activate a different item.
- [x] Grab a thumb off-center, drag scrollbars and dividers to both limits,
  release outside the starting region, lose focus mid-drag, and resize
  across a compact-layout breakpoint.
- [x] Send real mouse reports through a PTY. Verify child-relative
  coordinates, local selection, wheel behavior, and capture cleanup. Run
  existing keyboard and terminal regression tests.
- [x] Document the verified gestures in the README and record the automated
  and manual checks completed on this branch.

## Verification

- The operator confirmed that a terminal drag selects text and stays bounded when
  the pointer crosses the pane edge.
- The mouse browsing PTY fixture selects the startup folder, inspects a commit,
  switches commit tabs, opens a filtered result, and checks the right-clicked
  session by ID. It launches another session and cancels preview setup. With
  the drawer beside the live child, it verifies PTY resizing, focus loss during
  a drag, child-relative press, release and wheel reports, and local Shift-drag.
  [Mouse browsing fixture](../tests/fixtures/app-server/mouse_browse_check.py)
- Router tests exercise page clicks, off-center thumb grabs, out-of-bounds
  release, input invalidation, clipped multi-line rows, and all three dividers
  across a compact breakpoint. They also cover expired clicks, removed session
  identities, disabled menu actions, overlapping dialogs, changed stop-session
  confirmations, and click-to-open promotion of a session preview. [Router tests](../src/tui/mouse.rs)
- The scrollback, shared terminal, keyboard shortcuts, drawer, checkout preview,
  Attention, and session-release PTY regressions exercise the existing input
  paths. The guard fixture checks that capture and terminal settings are restored
  on handoff, error, and panic. [PTY fixtures](../tests/fixtures/app-server)
