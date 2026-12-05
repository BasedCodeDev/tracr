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
in independently foldable Tracked and Untracked trees. Changed folder rows show recursive file counts and change totals.
A third section exposes ignored paths one directory at a time. Its inventory is read only while expanded and never contributes to graph counts.
Same-checkout refreshes retain section and directory fold state.
File rows show staging labels and net changes against HEAD. Selecting a file reveals its
full project-relative path, including both paths of a recognized rename.
The zoomed pane also supports opening file diffs. Status revisions refresh
the views even when counts stay the same. Replaced requests are canceled
so results stay tied to the selected checkout and file.

## Consequences

The graph can expose dirty linked and detached checkouts while browsing
main. Clean and unborn checkouts contribute no node. Multiple nodes can
attach to a single loaded commit without changing commit and session
identities. File reads and failures remain scoped to the selected checkout.
