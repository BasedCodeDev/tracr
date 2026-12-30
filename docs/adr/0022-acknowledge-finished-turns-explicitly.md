# Acknowledge finished turns explicitly

## Context

Passing through a window can clear an unseen reply before anyone reads it.
Windows sharing the completion store can also observe the same turn ending
in different orders.

## Decision

Keep the shared turn generations from [ADR 0012](0012-track-unseen-session-completions.md).
Remember whether the conversation was running when it became visible.
A window watching that turn finish can clear its generation even when a
background window recorded completion first. Returning to an already finished
turn opens the checkout review panel in the controlling terminal.

## Consequences

Switching windows preserves the unread marker. The view retains one review
and its scroll position while hidden. Returning to chat or choosing a preview
action acknowledges only the displayed generation. Preview approval remains
independent. The window title can show work in attached chats without changing
which conversation owns the reply or receives input.
