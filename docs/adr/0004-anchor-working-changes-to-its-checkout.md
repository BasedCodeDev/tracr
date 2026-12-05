# Anchor Working changes to its checkout

## Context

Git history uses commit identity, while staged, unstaged, and untracked
changes belong to individual checkouts. Linked and detached checkouts can
share a commit while their index and working tree contents differ. A row
tied to the browsed checkout cannot represent a dirty sibling at an older
commit.

## Decision

The graph presentation adds a selectable node for each dirty checkout
with a HEAD commit. It connects the node to that commit and uses the
checkout path as its selection identity. Checkouts sharing HEAD get
distinct labels. Follow HEAD selects the commit. When a selected node
disappears after a commit or discard, selection follows that checkout's
current HEAD.

Both views read the selected checkout asynchronously and list its changed files
in project-relative path order. Each row shows all applicable staging labels
and the net extent against HEAD. A recognized rename shows both paths. The normal-view dialog shows the file list.
The zoomed pane also supports opening file diffs. Status revisions refresh
the views even when counts stay the same. Replaced requests are canceled
so results stay tied to the selected checkout and file.

## Consequences

The graph can expose dirty linked and detached checkouts while browsing
main. Clean and unborn checkouts contribute no node. Multiple nodes can
attach to a single loaded commit without changing commit and session
identities. File reads and failures remain scoped to the selected checkout.
