# Share checkout review status across windows

## Context

An F5 preview belongs to a Tracr view. Its session may be visible in other
windows and in workspace indicators. A terminal host can outlive a client
upgrade, and an agent can ask for input during a review.

## Decision

Keep Reviewing separate from provider activity. Associate the session key
with the launched process while the review is open. Waiting and Error
interrupt the review until the agent is unblocked. Explicit dismissal clears
the indicator even if the process continues running.

Publish optional review metadata through the host and a locked record in
the private Tracr runtime directory. Readers combine both sources. The
publisher holds the lock so readers can discard records left after a crash.

## Consequences

Updated clients can share reviews without replacing a live host. Older
launchers cannot publish them. The display can change without modifying
session history, completion acknowledgements or provider lifecycle checks.
