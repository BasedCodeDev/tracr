# Keep session history local to each Tracr view

## Context

Activity groups open sessions by project across windows. Its ordering cannot tell a user which conversation they just left in this window. A shared history would also change when someone switches sessions in another view.

## Decision

Record visits in each view’s terminal manager when control changes. Associate a visit with its terminal and conversation identity so a replacement conversation cannot inherit a known session’s place. Derive the list from open terminals, showing the current session first and previous sessions once each in reverse visit order.

Activity displays history as a separate section with its own selection and scroll position. The first Tab selects the previous session when available. Activation reuses an existing terminal or focuses its controlling view.

## Consequences

History spans projects and resets on restart. A swap updates both views. Watching a session or focusing another window does not reorder the local list. Stopped terminals drop out, and a disappearing selection requires a new choice before Enter can open another row.
