# Working changes in the Git graph

- Status: Verified against the revised design
- Approval: The user approved the revised design, including the file-list-only dialog.
- Worktree: `.worktrees/working-changes`
- Feature branch: `working-changes`
- Local merge target: `main`
- Previous verified checkpoint: `db0a019`
- Local merge `dd64c92` was undone. The previous implementation and numbered tasks remain on this feature branch.

## User problem

The current implementation displays a single text row above the browsed checkout's HEAD. A dirty linked worktree such as `project-sessions` can be visible elsewhere in the graph with an asterisk and still offer no working changes node beside its own history.

## Revised design

- A checkout's uncommitted changes appear as a selectable hollow circle in the Git graph. Put the node above the commit the checkout is based on, with a visible connection to that commit. A dirty linked worktree is discoverable at its own HEAD while the user browses the repository's main checkout. This replaces the previous single-row decision (Q1).
- Show the working changes for the checkout represented by the selected node. Use the checkout path as its identity. Highlight a node with the keyboard or select it by clicking. In normal Git, `i` opens its file list. In zoomed Git, the file list follows the selected node and `i` focuses the right pane (Q9).
- Show a node when a checkout with a HEAD commit has staged, unstaged or untracked changes (Q7). This preserves the earlier exclusion of unborn checkouts (Q2). A clean checkout has no node.
- If dirty worktrees share a HEAD, show a distinct hollow node labeled with its checkout name for each. Connect each node to the shared commit (Q8).
- When a selected node disappears because the checkout becomes clean, move graph selection to that checkout's current HEAD. A commit moves selection to the new HEAD. Discarding changes returns selection to the existing HEAD (Q10, accepted default).
- Both file lists show staged, unstaged and untracked entries. A path can appear in both the staged and unstaged groups. Keep the view read-only and refresh it from the represented checkout (Q4).
- The normal-view information dialog shows the file list only (Q11, explicit scope decision). Per-file diff work is outside this revision. The existing zoomed diff flow is covered by regression checks (Q6).

## Acceptance criteria

- **AC1.** A dirty worktree whose HEAD is lower in the shared history has a selectable, connected hollow node above its own commit. Verify this while browsing main, with another dirty checkout visible elsewhere in the graph.
- **AC2.** In normal Git, `i` on the highlighted node opens its checkout's file list in a dialog. In zoomed Git, selecting the node shows that file list on the right, and `i` focuses that pane. A commit selection shows its commit details.
- **AC3.** Clean checkouts and checkouts without a HEAD commit have no node.
- **AC4.** Both file lists group staged, unstaged and untracked changes. A path with both staged and unstaged edits appears in both groups.
- **AC5.** Follow HEAD selects the commit. Two dirty checkouts at the same HEAD have distinct, labeled nodes tied to their shared commit, and each node shows only its own checkout's files. Commit and session rows continue to expose their own actions.
- **AC6.** The normal-view information dialog provides a read-only file list. In zoomed Git, the existing per-file diff flow still opens a diff with Enter or a click and returns to the file list with Escape.
- **AC7.** File edits with unchanged counts, staging, committing and manual refresh update the applicable checkout's details. The node appears when the checkout becomes dirty and disappears when it becomes clean. If selected when it disappears, selection moves to that checkout's current HEAD, including the new commit if HEAD advanced.
- **AC8.** Changing the selected node or file cannot show a superseded result from another checkout or file. Read failures leave graph navigation usable.

## Prior tasks and verification

The design revision reopens tasks 1 and 3. Task 3 depends on the revised graph selection from task 1 and the existing checkout reads from task 2. The previous graph and terminal acceptance results covered only the selected checkout's node and cannot verify AC1–AC3 or the new shared-HEAD behavior in AC5. Task 2's checkout-scoped Git reads and the baseline fixture repairs in tasks 4–6 remain applicable. The original review and test results are recorded in `db0a019:SPEC.md`. The current task files record implementation and focused checks.

## Closeout verification

Reviewed `8fced19ef4c6879e50e4b01ae83555a76508fc43` against local `main` at
`ed7ac790d543fce3fdb902b36220904e24c19cf1`. The feature had no staged,
unstaged, or untracked implementation changes and no remaining task worktrees.

- AC1, AC3, AC5, and AC7 passed in the graph presentation, rendering, TUI,
  and worktree status tests. They cover older and shared HEADs, clean and
  unborn checkout omission, commit and session actions, and selection after
  discard or commit.
- AC2, AC4, and AC6–AC8 passed in the Working changes PTY fixture. It opens
  dirty sibling checkouts from main, exercises the dialog and zoomed pane,
  and verifies grouped and partially staged files, diffs, unchanged-count
  edits, staging, commit, and delayed or failed status reads.
- `scripts/check.sh --offline` passed formatting, build, Clippy, 520 Rust
  tests, 61 Python tests, and all terminal stages except checkout preview.
  Ten manual Rust cases were ignored. The preview dialog's command was
  below the visible region at the longer scratch path. The unchanged
  checkout-preview fixture passed with `TMPDIR` set to the checkout's `.tmp`.
- `git diff --check main...HEAD` passed on the reviewed revision.
