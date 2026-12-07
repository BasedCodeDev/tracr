# Tracr design

Tracr is an agentic development environment (ADE). A workspace gives the user a place to browse sessions and Git history for a project. Activity gives the user a way to jump to an open session across projects.

## Workspaces and projects

One local Git repository is one workspace. Its main checkout and all linked worktrees belong to that workspace. Tracr presents worktrees as branch checkouts within the project, including when a worktree lives elsewhere on disk. Separate clones and nested independent repositories have their own workspaces.

Opening a directory inside a repository resolves to its nearest enclosing checkout and follows Git’s worktree association to the owning repository. The workspace opens with its full session list and repository history. The selected directory remains the default for path-specific actions such as creating a session.

Outside Git, the nearest directory at or above the selected path with a valid `.aiproj/project` marker defines the workspace. Its session scope covers the folders belonging to that project. A directory with no enclosing project can open as a folder workspace, with Sessions scoped to that directory.

The `.aiproj/project` marker records agent-project setup. On an explicit open where setup is missing, Tracr offers the existing **Create agent project?** dialog. Accepting creates the marker at the main checkout root for Git or in the selected folder outside Git. Declining leaves the workspace open in Sessions. **Don’t ask again** is remembered for the repository and all its linked worktrees, or for the selected folder outside Git. Git transcript capture retains its [checkout-level rules](adr/0005-store-shared-agent-transcripts-in-each-checkout.md).

## Modes

| Mode | Purpose | Shortcut |
|---|---|---|
| Activity | Find and switch to open sessions across projects in the existing quick-launch view. | `Alt+backtick` |
| Projects | Choose the workspace for Sessions and Git using the folder tree and project filter. | `Alt+1` |
| Sessions | List sessions in the open workspace. Search filters this list. | `Alt+2` |
| Git | View Git history and worktree information for the open repository. | `Alt+3` |

Projects, Sessions, and Git share one centered border. The tabs sit on the top-left edge. Projects is always available. Opening a workspace adds Sessions, and opening a Git workspace also adds Git. Activity has its own quick-launch view.

Tab labels are centered in equal-width square brackets. The active tab has a cyan background. Holding Alt prefixes each available label with its shortcut number and a middle dot, as in `2 · Sessions`. Each tab reserves room for its number so its brackets and click target stay in place.

The top-right edge shows the highlighted folder path in Projects and the open workspace root in Sessions and Git. On narrow terminals, tabs take priority and the path shortens from the left. Content fills the area inside the border. The Projects filter shows its current query, and Git keeps its history/details divider and focus indicators. Actions occupies a consistent position on the bottom edge, which also carries status messages when needed.

Projects, Sessions, Git, and Activity mark the exact session controlled by this view with ▣, even when the agent is idle. If its row is visible on entry, a soft background sweep moves left to right once and settles into a quiet tint. Scrolling or filtering the row into view applies the tint immediately. Keyboard selection takes priority and keeps ▣ visible. Sessions controlled by another view retain ↪.

Alt plus backtick opens Activity. Alt+1, Alt+2, and Alt+3 open Projects, Sessions, and Git directly from the coding terminal or another mode. Repeating a mode shortcut keeps that mode open. Foreground dialogs handle Escape first. Escape returns to Projects when there is no active session terminal or no workspace is open. With both a workspace and an active terminal, Escape hides modes and returns input to the terminal. Shifted shortcuts remain available as compatibility bindings. Requesting Sessions or Git before a workspace opens shows Projects with brief, nonmodal guidance.

## Opening a workspace

- `tracr` starts in Projects and highlights the last location or the launch directory. Navigating the tree or filtering projects changes the highlighted candidate. Confirm a folder row to open its workspace and enter Sessions, regardless of how many sessions it contains.
- The chooser shows session rows and activity indicators for context. The cursor moves between workspace candidates, skipping linked worktree rows, session rows, terminal summaries, recovery headings, and paths known to be unavailable. The chooser dims the rows the cursor skips. Unlinked and Unknown session recovery is available through global Actions, including before a workspace opens.
- Escape cancels an unconfirmed workspace change and preserves the open workspace.
- `tracr PATH`, including `tracr .`, opens the workspace for the supplied directory directly. A missing directory opens the chooser with a brief message. The direct invocation replaces the `browse` subcommand.

## Sessions

Sessions opens with the search field focused and Deep search to its right. An empty query shows the workspace’s sessions across its checkouts, with archives hidden by default. As in Activity, sub-agents appear beneath their parent with tree connectors, including across linked worktrees. A search that matches only a child shows that session on its own. Status and title take priority, followed by the worktree and the time since the last update when space permits. A matching deep-search excerpt can appear below the row.

Typing in the field or results filters the list. Down from the field selects the first result, and Up from the first result returns to the field. Enter opens the selected session in its own checkout. Tab cycles through search, Deep search, results, New session, and New worktree. Enter or Space on the toggle changes Deep search. Clicking it returns focus to search.

The bottom-right New session button opens the existing checkout chooser. New worktree starts from the opened checkout’s HEAD when worktree creation is available. Pressing **?** opens Actions from either the search field or results, including the command to show archived sessions.

## Git

Git opens with history focused. When the workspace can fit both panes, the right pane shows the selected commit, the commit associated with a branch or session row, or the selected checkout’s working changes. Tab switches focus, clicking a pane focuses it, and dragging the divider adjusts the space each pane receives.

When the panes no longer fit, history takes the full width and regains focus. Pressing `i` on a commit opens its information in a dialog. Escape returns to the selected history row. Widening the workspace restores the details pane for that selection with history focused.

Commit inspection starts on **1 Files** in both layouts. **2 Info** shows the message and **3 Details** shows commit metadata. Numbers, Left and Right, and clicks switch tabs. The pane keeps the selected tab while browsing commits.
