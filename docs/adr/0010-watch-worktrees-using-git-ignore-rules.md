# Watch worktrees using Git ignore rules

## Context

Recursive checkout and Git common-directory watches exhausted the user's shared Linux inotify quota. Each window registered watches inside ignored build trees and the Git object store. Tracr needs live status for listed worktrees even when another project is selected.

## Decision

Tracr maintains nonrecursive directory watches for eligible checkout directories and targeted subscriptions for Git metadata. The registration worker applies Git ignore rules before descending, handles linked checkouts and submodules in their repository context, and reconciles subscriptions as coverage changes. Explicit Refresh rereads status. Expanding an ignored directory reads its listing on demand.

## Consequences

Adding directories inside an ignored build tree consumes no additional watches. A tracked edit inside an ignored directory can remain undiscovered until Refresh. An expanded ignored listing retains its snapshot across unrelated edits. Linux windows with matching inventories can [share the status monitor](../multi-client-performance.md). When the owner exits, another window rebuilds the subscriptions. Windows without shared runtime storage maintain independent watches.
