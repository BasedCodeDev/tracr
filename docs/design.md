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
| Activity | Find and switch to open sessions across projects in the existing quick-launch view. | `Ctrl+Shift+backtick` |
| Open Workspace | Choose the workspace for Sessions and Git using the folder tree and project filter. | `Ctrl+Shift+1` |
| Sessions | List sessions in the open workspace. Search filters this list. | `Ctrl+Shift+2` |
| Git | View Git history and worktree information for the open repository. | `Ctrl+Shift+3` |

Open Workspace, Sessions, and Git share a clickable navigation row. One mode occupies the workspace area at a time. Sessions and Git show which workspace is open. Git is available for Git workspaces. Activity retains its own interface and return behavior.

Both shortcut families switch directly between modes, including from Activity. Keep `Alt+Shift+backtick` for Activity and the existing `Alt` and `Alt+Shift` number bindings for workspace navigation. If Sessions or Git is requested before a workspace opens, show Open Workspace. Any guidance is brief on-screen text that leaves the chooser ready for input.

## Opening a workspace

- `tracr` starts in Open Workspace and highlights the last location or the launch directory. Navigating the tree or filtering projects changes the highlighted candidate. Confirm a folder row to open its workspace and enter Sessions, regardless of how many sessions it contains.
- The chooser shows session rows and activity indicators for context. The cursor moves between workspace candidates, skipping linked worktree rows, session rows, terminal summaries, recovery headings, and paths known to be unavailable. The chooser dims the rows the cursor skips. Unlinked and Unknown session recovery is available through global Actions, including before a workspace opens.
- Escape from the chooser before confirmation restores the previous mode and workspace when one exists.
- `tracr PATH`, including `tracr .`, opens the workspace for the supplied directory directly. A missing directory opens the chooser with a brief message. The direct invocation replaces the `browse` subcommand.
