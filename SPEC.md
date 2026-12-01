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
- Show the working changes for the checkout represented by the selected node. Use the checkout path as its identity. Highlight a node with the keyboard or select it by clicking. In normal Git, `i` opens its file list. In zoomed Git, the file list follows the selected node and `i` focuses the right pane (Q9).
- Show a node when a checkout with a HEAD commit has staged, unstaged or untracked changes (Q7). This preserves the earlier exclusion of unborn checkouts (Q2). A clean checkout has no node.
- If dirty worktrees share a HEAD, show a distinct hollow node labeled with its checkout name for each. Connect each node to the shared commit (Q8).
- Keep the approved staged, unstaged and untracked file groups, per-file diffs, and read-only live refresh (Q4 and Q6). Git can list the same path in both staged and unstaged when the index and working tree differ.

## Acceptance criteria

- **AC1.** A dirty worktree whose HEAD is lower in the shared history has a selectable, connected hollow node above its own commit. Verify this while browsing main, with another dirty checkout visible elsewhere in the graph.
- **AC2.** In normal Git, `i` on the highlighted node opens its checkout's file list. In zoomed Git, selecting the node shows that file list on the right, and `i` focuses that pane. A commit selection shows its commit details.
- **AC3.** Clean checkouts and checkouts without a HEAD commit have no node.
- **AC4.** The file list groups staged, unstaged and untracked changes and shows the correct comparison for each selected entry, including when a path appears in two groups.
- **AC5.** Follow HEAD selects the commit. Two dirty checkouts at the same HEAD have distinct, labeled nodes tied to their shared commit, and each node shows only its own checkout's files. Commit and session rows continue to expose their own actions.
- **AC6.** In zoomed Git, Enter or clicking a file opens its diff. Escape returns to the file list at that file. Normal-dialog diff behavior is pending Q11.
- **AC7.** File edits with unchanged counts, staging, committing and manual refresh update the applicable checkout's details. The node appears when the checkout becomes dirty and disappears when it becomes clean. Selection after removal is pending Q10.
- **AC8.** Changing the selected node or file cannot show a superseded result from another checkout or file. Read failures leave graph navigation usable.

## Prior tasks and verification

Tasks 1 and 3 require review against the revised graph and information behavior before implementation resumes. The previous graph and terminal acceptance results covered only the selected checkout's node and cannot verify AC1–AC3 or the new shared-HEAD behavior in AC5. Task 2's checkout-scoped Git reads and the baseline fixture repairs in tasks 4–6 remain relevant. The original review and test results are recorded in `db0a019:SPEC.md`.

## Open decisions

Q10–Q11 are pending.

## Pending round

**Round 2 — Selection and file details**

| Decision | Recommendation |
|---|---|
| **Q10.** When the selected node disappears because its checkout is clean, should the graph select that checkout’s current HEAD commit? | **Yes.** After a commit, this shows the commit that took the changes. After changes are discarded, it returns to the same HEAD. |
| **Q11.** Should the normal Git view’s information dialog let you open per-file diffs as well as browse the file list? | **Yes.** The dialog and zoomed pane expose the same file details with Enter to open a diff and Escape to return to the list. |

Reply with any changes or questions. I’ll accept the other in-scope recommendations. Say “continue” to accept the whole round.
