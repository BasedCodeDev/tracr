# Working changes in the Git graph

- Status: Reopened for design review
- Worktree: `.worktrees/working-changes`
- Feature branch: `working-changes`
- Local merge target: `main`
- Previous verified checkpoint: `db0a019`
- Local merge `dd64c92` was undone. The previous implementation and numbered tasks remain on this feature branch.

## User problem

The current implementation displays a single text row above the browsed checkout's HEAD. A dirty linked worktree such as `project-sessions` can be visible elsewhere in the graph with an asterisk and still offer no working changes node beside its own history.

## Revised behavior agreed so far

- A checkout's uncommitted changes appear as a selectable hollow circle in the Git graph. Put the node above the commit the checkout is based on, with a visible connection to that commit. A dirty linked worktree is discoverable at its own HEAD while the user browses the repository's main checkout. This replaces the previous single-row decision (Q1).
- Show the working changes for the checkout represented by the selected node. Use the checkout path as its identity. Keep the right-hand details when Git is zoomed. The normal-layout information entry point and exact selection behavior are under review.
- The node requires a HEAD commit, preserving the user's earlier clarification about unborn checkouts (Q2). Whether to display a node for a clean checkout is reopened in Q7.
- Keep the approved staged, unstaged and untracked file groups, per-file diffs, and read-only live refresh (Q4 and Q6). Git can list the same path in both staged and unstaged when the index and working tree differ.

## Acceptance criteria

- **AC1.** A dirty worktree whose HEAD is lower in the shared history has a selectable, connected hollow node above its own commit. Verify this while browsing main, with another dirty checkout visible elsewhere in the graph.
- **AC2.** In zoomed Git, selecting a node shows its checkout's files on the right. A commit selection shows its commit details. Normal-layout invocation is pending Q9.
- **AC3.** A checkout without a HEAD commit has no node. Clean checkout behavior is pending Q7.
- **AC4.** The file list groups staged, unstaged and untracked changes and shows the correct comparison for each selected entry, including when a path appears in two groups.
- **AC5.** Follow HEAD selects the commit. Checkouts with a shared HEAD remain independently inspectable. The graph treatment is pending Q8. Commit and session rows continue to expose their own actions.
- **AC6.** Enter or clicking a file opens its diff. Escape returns to the file list at that file.
- **AC7.** File edits with unchanged counts, staging, committing and manual refresh update the applicable checkout's details. Node transitions are pending Q7.
- **AC8.** Changing the selected node or file cannot show a superseded result from another checkout or file. Read failures leave graph navigation usable.

## Prior tasks and verification

Tasks 1 and 3 require review against the revised graph and information behavior before implementation resumes. The previous graph and terminal acceptance results covered only the selected checkout's node and cannot verify AC1–AC3 or the new shared-HEAD behavior in AC5. Task 2's checkout-scoped Git reads and the baseline fixture repairs in tasks 4–6 remain relevant. The original review and test results are recorded in `db0a019:SPEC.md`.

## Open decisions

Q7–Q9 are pending. Selection when a node disappears depends on Q7.

## Pending round

**Round 1 — Working changes in the graph**

| Decision | Recommendation |
|---|---|
| **Q7.** Should a hollow node appear only while its checkout has staged, unstaged, or untracked changes? | **Yes.** It represents the changes flagged by the checkout’s asterisk and keeps clean branches from adding rows to the graph. |
| **Q8.** If two dirty worktrees share a HEAD commit, should each get its own labeled hollow node connected to that commit? | **Yes.** Each worktree has its own files and index. A node labeled with its checkout name makes either set of changes accessible from the same commit. |
| **Q9.** Should you be able to highlight a node with the keyboard or click it, then press `i` to open its file list from the normal Git view? | **Yes.** It uses the existing Git information shortcut. In the zoomed Git view, the file list follows the selected node and `i` focuses the details pane. |

Reply with any changes or questions. I’ll accept the other in-scope recommendations. Say “continue” to accept the whole round.
