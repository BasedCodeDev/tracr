# tracr

tracr runs on Linux and Windows. Use it to browse Codex sessions by folder,
search metadata and conversation content, and resume work in the same terminal. Browsing and
resume pass automated checks and isolated real-Codex acceptance with Codex 0.167.2.
Relink individual sessions or move a folder and its sessions together, with
single-session recovery verified on Codex 0.167.2 and 0.169.0 and family relinking verified on 0.173.0.

## Install

On Linux x86_64 or ARM64:

```sh
curl -fsSL https://raw.githubusercontent.com/BasedCodeDev/tracr/main/install.sh | sh
```

The current Linux preview is [v0.9.1](https://github.com/BasedCodeDev/tracr/releases/tag/v0.9.1).
You can also [install from source](#install-from-source).

The installer downloads the preview binary, verifies SHA-256 checksums, and
installs to `~/.local/bin`. No Rust or `sudo` is needed. Install Codex separately,
then start in your project:

```sh
tracr .
```

If `tracr` is not found, add `~/.local/bin` to your PATH:

```sh
export PATH="$HOME/.local/bin:$PATH"
```

Add that line to your shell configuration to keep it across terminals. Run the
install command again to update to the preview selected by the current installer.

On **Windows 10 (1809 or newer) or Windows 11, x64**, run this in PowerShell to install or update:

```powershell
& ([scriptblock]::Create((Invoke-WebRequest -UseBasicParsing 'https://raw.githubusercontent.com/BasedCodeDev/tracr/main/install.ps1').Content))
```

The Windows installer selects preview **v0.9.1**, verifies the binary and license notices,
and adds `%LOCALAPPDATA%\Programs\tracr` to your user PATH. Install Codex separately,
then run `tracr .` from your project in Windows Terminal. Rerun the same command to update.
If Windows reports that the executable is in use, close Tracr and its hosted sessions and retry.
Set `TRACR_INSTALL_DIR` or `TRACR_VERSION` in PowerShell to override the directory or preview.
To install a locally built release before publication, run `.\install.ps1 -ReleaseDirectory <bundle-directory>` from the checkout.

Session browsing, search, and hosted terminals use native Windows paths and processes.
Hyprland window activation and inspection of standalone Linux process groups are Linux-specific.

<details>
<summary>Custom installation, specific versions, and removal</summary>

```sh
curl -fsSL https://raw.githubusercontent.com/BasedCodeDev/tracr/main/install.sh | \
  TRACR_INSTALL_DIR="$HOME/bin" TRACR_VERSION=v0.9.1 sh
```

Installation directories must be absolute. License notices are saved in
`${XDG_DATA_HOME:-$HOME/.local/share}/tracr`. The installer leaves an existing
binary untouched if downloading, verification, or the version check fails.
It does not modify your shell configuration.

To uninstall the default installation, remove `~/.local/bin/tracr`. You may also
remove its license-notice directory above. Your Codex sessions are preserved.
Manual binaries and checksums are available from GitHub Releases.

</details>

### Codex skill

The Linux and Windows installers run `tracr skill install` by default when the
verified binary bundles the skill. Set `TRACR_INSTALL_SKILL=0` to opt out.
Older releases, including v0.8.0, skip this step. With a source build, run
the command yourself. Use `tracr --help` to check for the `skill` command.

```sh
tracr skill status
tracr skill install
tracr skill uninstall
```

The skill lives at `$CODEX_HOME/skills/tracr/SKILL.md`, normally
`~/.codex/skills/tracr/SKILL.md`. Select a different home with
`tracr --codex-home PATH skill install`. Status reports `absent`, `current`,
`outdated` or `modified`. Tracr updates or removes only unchanged copies it
installed. If an existing skill has local edits, inspect and preserve them
before replacing it. Run `tracr skill uninstall` before removing the binary
if you also want to remove the managed copy.

### Install from source

With Rust and Cargo installed:

```sh
cargo install --git https://github.com/BasedCodeDev/tracr.git --locked
```

This installs to `~/.cargo/bin`; ensure that directory is on PATH. Developers can
also use `cargo install --path . --locked` from a checkout.

### Omarchy workspace indicators

[Tracr Workspaces](https://github.com/BasedCodeDev/tracr-pips#install-on-omarchy)
adds a status indicator beside the workspace of each session displayed in a Tracr window.
Hover to see the session title and status, or click to focus its window.
A pulsing light green ▶ means **Reviewing**. Click it to focus the preview
application. If Tracr cannot identify a unique application window, the click
takes you to Tracr. Update both Tracr and the plugin to see this status.
Updated windows share reviews through the private runtime directory even
with an older terminal host. The window launching the preview and the one
displaying its status both need review support. Other windows can stay open.

On x86-64 Omarchy with the Quickshell bar, install the optional plugin with this command.

```sh
omarchy plugin add https://github.com/BasedCodeDev/tracr-pips.git --enable
```

## Build and run

For the shortest build-and-run workflow:

```sh
./dev.sh                  # Build and browse live Codex sessions
./dev.sh .                # Build and browse the current folder
./dev.sh list --json      # Build and print the live inventory
```

The script works from any directory, finds rustup in the Cargo bin directory,
uses the pinned toolchain when installed (otherwise installed stable), generates
`Cargo.lock` on the first run, and builds with `--locked` before launching.
Application paths resolve relative to the directory you launch the script from. Set `TRACR_TOOLCHAIN` to
override toolchain selection. The first build needs crates.io connectivity.
Use `./dev.sh --help` for script options or `./dev.sh -- --help`
for the application's help.

Interactive browsing watches source files by default (requires Python 3). Saving a
file rebuilds in the background and restarts tracr after a successful build.
Compilation failures leave the current browser running; diagnostics are written
to the temporary log printed at startup, which you can follow with `tail -f`.
The log remains available after exit. Edits during a build queue another build.
Reload waits for interactive Codex sessions and running file/session operations
to finish. Temporary UI state resets; the existing saved-folder behavior applies.
Quitting tracr exits the watcher, and commands such as `list --json` run once.

To investigate an intermittent loading delay, create a directory and set
`TRACR_STARTUP_TRACE_DIR` for the launch you normally use:

```sh
mkdir -p ~/.cache/tracr/startup-traces
TRACR_STARTUP_TRACE_DIR="$HOME/.cache/tracr/startup-traces" tracr
```

Each launch writes a private `tracr-startup-*.jsonl` file as it runs. Compare
`ui_first_session_frame` and `ui_discovery_complete_frame` between a fast and
slow launch. The trace times Codex initialization, database and reconciled
listing, the UI, and Git separately. A stage with a start and no matching end
(same `span` number) is still in progress if Tracr is running. Times are in
microseconds. The trace contains no session content, IDs, or folder paths.

Use `./dev.sh --once [arguments...]` for the original build-and-run
workflow without Python or watching. Runner options must precede application arguments; `--` ends runner option
parsing and the remaining arguments are passed unchanged to tracr. Non-terminal
invocations also use the one-shot workflow. The watcher checks `src/`, Cargo
and toolchain configuration, and development-runner scripts every 500 ms, with a
300 ms debounce. Build outputs and unrelated files do not trigger rebuilds.
Changes to the runner itself require restarting `dev.sh` to load its new logic.

Install Rust using your preferred method, including the toolchain pinned in
`rust-toolchain.toml` (1.99.1, with rustfmt and Clippy). Then run:

```sh
cargo build --locked
cargo run --locked -- --fixture tests/fixtures/sessions/catalog.json
cargo run --locked -- list --fixture tests/fixtures/sessions/catalog.json --include-archived --json
cargo run --locked -- list --json
cargo run --locked
```

Rust 1.99.1, Cargo, rustfmt, and Clippy are installed in the development
machine's `~/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin` directory.
The shell does not currently include `~/.cargo/bin` on PATH. Load
`~/.cargo/env` in your shell to expose rustup and Cargo. If rustup requests the
pinned toolchain despite the identical version being installed as `stable`,
`cargo +stable` selects that installed toolchain explicitly.

The application builds with the checked-in `Cargo.lock`. Formatting, all-target
Clippy, and the full Rust suite pass after fetching the test dependencies.
The suite caught a fixture/live-source argument conflict, now fixed for either
option ordering. Real Codex interactive acceptance passes in a normal terminal for both history formats; see [validation status](docs/validation.md).

## Configuration

Optional configuration is read from `$XDG_CONFIG_HOME/tracr/config.toml`, falling
back to `~/.config/tracr/config.toml`. Override with `--config PATH`.

```toml
codex_homes = ["/home/me/.codex", "../other-codex-home"]
```

Repeated `--codex-home PATH` options replace configured homes. Otherwise configured
homes take precedence over `CODEX_HOME`, which takes precedence over `~/.codex`.
Relative CLI and environment paths use the invocation directory; relative paths
in the TOML file use its parent directory. Paths are normalized lexically and do
not need to exist. Symlink aliases remain distinct sources. A missing default
configuration uses defaults. When the interactive browser finds an invalid default
config, it saves the original beside it as `config.toml.invalid-*`, resets the
config to defaults, and displays the reason and backup path. If recovery cannot
save the files, the browser uses defaults for that session. Explicit `--config`
paths and scripted commands retain their usual error handling.
XDG directory variables must be absolute; relative values use standard fallbacks.

Use `--codex-bin /absolute/path/to/codex` to override the executable found on PATH.
Relative executable paths containing directory components resolve against the
invocation directory. Each configured home has its own app-server process.

Fixture mode rejects explicit `--codex-home` options. Configuration is still
validated, but no live provider is instantiated. tracr resolves state/cache paths
without creating directories. Browsing issues metadata-only requests; explicitly confirmed relinking uses native session settings operations. Codex may maintain its own indexes during
discovery; this is not a byte-for-byte immutable filesystem operation.

## Fixture format

A fixture is a JSON object with `sessions`, optional `page_size` (default 100),
and optional zero-based `fail_at_page` to simulate partial discovery failure.
See `tests/fixtures/sessions/catalog.json` for the session schema. Relative `cwd`
paths resolve against the fixture directory. These metadata fixtures are separate
from the milestone 1 history-storage fixtures.

Output defaults to non-archived sessions, newest activity first with session
identity as the tie-breaker. JSON contains `sessions`, `complete`, and `error`;
each session includes a `folder_status`. Live and fixture listings also include
per-source diagnostics in `sources`. Text output escapes terminal controls.
On a later-page error the command retains accumulated results and exits with 1.
Invalid arguments exit with 2; configuration/provider errors exit with 1.

## Look up a session's window

`tracr session-window SESSION_ID` queries the existing terminal host without
starting a TUI or changing focus. It prints one JSON object and exits zero on
success. `status` is `ok` and `window` contains `instance`, `stable_id`,
`address`, `pid`, and optional `pane` (`pane_id` and `terminal_id`). Check the
identity again immediately before using it; the session may move or close after
the lookup. Nonzero results have `status` set to `missing`, `ambiguous`,
`unsupported`, `stale`, or `platform` and no window. Session IDs must identify
one current hosted conversation across configured sources.

The current Linux adapter cannot establish the required native association,
so new views currently report `unsupported`. Legacy title-derived registrations
are deliberately excluded from this lookup.

## Agent activity from the command line

Run `tracr worktrees [PATH]` to get a one-shot JSON snapshot of a repository's
registered worktrees and loaded Codex agents. PATH defaults to the current
folder; main checkouts, linked worktrees, and their subfolders resolve to the
same repository. Tracr's UI does not need to be running.

```sh
tracr worktrees
tracr worktrees /path/to/repository
tracr worktrees --text
tracr --codex-home ~/.codex worktrees
```

JSON has `schema_version: 1`, `repository` (the absolute common Git directory),
`worktrees`, `complete`, `error`, and per-source diagnostics in `sources`.
Each worktree has `path`, `branch` (a full ref or null), `head`, `bare`, `locked`,
`prunable`, and `agents`. Agents include their composite `key` (provider, source,
native ID), `title`, `cwd`, and structured `status`, for example
`{"status":"running"}` or
`{"status":"waiting","approval":true,"input":false}`. Idle, error, and unknown
loaded sessions are included; unloaded history and guardian sessions are omitted.
Worktrees are sorted by path and agents by key. The calling agent is included if
visible to the configured sources.

The command queries existing Codex daemons passively, without resuming sessions,
starting turns, or answering approvals. Existing `--config`, `--codex-home`, and
`--codex-bin` options apply. Independently hosted agents and older Codex versions
without daemon support may not be observable.

Always check `complete` before interpreting an empty agent array. Source failures,
timeouts, or unresolved session directories produce an incomplete report while
preserving available results. Exit codes are 0 for a complete snapshot, 1 for
incomplete results or operational errors, and 2 for invalid arguments. Operational
errors in JSON mode use the same envelope. `--text` prints a readable table and
reports failures on stderr. This snapshot is an observation, not a worktree lock
or reservation; activity can change immediately after it is read.

## Terminal browsing

`tracr` launches the terminal interface. Use
`tracr --fixture tests/fixtures/sessions/catalog.json` for synthetic data.
The interface requires a terminal on stdin and stdout. Use `tracr list` in pipelines.

Pass a directory directly, such as `tracr .` or `tracr ~/Work/Seb.SysAdmin`,
to open its workspace in **Sessions**. Run `tracr` without a path to start in
**Projects**. Tracr highlights the last visited location or the current
directory on the first launch. Press **Enter** to open that workspace.

A Git workspace is one local repository, including its main checkout and all
linked worktrees. A subdirectory opens its nearest containing repository, and
a linked worktree opens its owning repository even when it is stored elsewhere.
Outside Git, the nearest ancestor with an agent project marker defines the
workspace. Without a marker, the selected directory is the workspace. The
directory you chose remains the default for path-specific actions.

An explicit open offers agent project setup when the marker is missing.
Tracr creates it in the Git workspace’s main checkout or in the selected
directory outside Git. Choose **Not now** to continue in Sessions or **Don’t
ask again** to remember the choice for the repository or directory.

In Sessions, select **New session** at the bottom right or choose **Create new session** from Actions.
In a Git workspace, choose the checkout first. Use **Choose folder…** to change the destination. With one configuration,
**Create session** is focused. With several, select the configuration to use.
Escape or Cancel returns to Sessions. A launch error stays in the dialog so
you can retry. On success, the new session receives keyboard input.

The last concrete folder is saved in `$XDG_STATE_HOME/tracr/browser-state.json`
(default `~/.local/state/tracr/browser-state.json`). Explicit paths override this
preference. Fixture browsing and `tracr list` never read or update it.

Relative paths use the caller’s current directory. A missing directory shows
Projects with a brief message. Existing files are rejected. Use
`tracr ./list` for a folder named `list` and `tracr -- -folder` for a path
beginning with a dash. Archives remain hidden until you toggle them.
The `list` command does not accept a folder argument.

The dev script builds inside the repository and launches from your caller directory,
so relative fixture and configuration arguments also resolve there.


Projects, Activity, and Sessions use `⑂` for an open branch and `⑃` for a merged
branch. In Sessions, Codex conversations show the checkout branch before the
working path, for example `⑂ topic · /project/src`. The open-branch icon pulses purple, like the `↪` indicator for a
session controlled by another view. A dim red `⑃` marks the default branch. When branch status is
unavailable, Sessions shows any known branch name. When status is unavailable in Projects, linked checkouts
use `◇` and the primary checkout shows its folder name alone. Git history shows the same branch-status icons inside checked-out local branch labels.
A linked checkout with unknown status keeps its `◇` marker.
An amber `*` after a checkout or branch name means it has staged,
unstaged, or untracked changes (ignored files are excluded). This also applies to
the main checkout. File notifications refresh status without reloading history;
select the checkout and choose **Worktree information** from Actions for counts,
or view them in session information. Counts can
overlap when a file has both staged and unstaged changes.

Git branches, worktree rows and history update automatically for the active
repository using native metadata notifications. Hidden history pauses graph reads;
worktree rows continue updating. Opening Git in a linked worktree follows that
worktree’s HEAD. Tracr uses the active terminal’s checkout when it belongs to
the workspace repository and falls back to the workspace folder otherwise.
Manual navigation pauses following until you press `f` or reopen Git in a
linked worktree.

Tracr does not poll Git periodically or recursively watch project files. If native
watching fails, the footer reports it; `r`, repository re-entry or reopening history
retries and refreshes the data. Filesystems that silently omit notifications may
require those refresh actions. Polling fallback is not implemented yet.

Saved stashes appear in Git history as `▣` nodes with muted-magenta
`[stash@{n}]` labels. All saved stashes are included, grouped immediately above
their original base commit, newest first within each group. A stash saved today
against an old commit therefore appears beside that old commit. Each stash has
one connection to its base; Git's internal index and untracked-file snapshots
are hidden unless independently referenced by ordinary history or a checkout.
Stash rows are read-only: Enter describes the stash, and worktree creation is
unavailable. Creating or removing stashes refreshes the history automatically.

The active Codex terminal fills the coding area. **Alt+1** opens Projects above it. The
**[Workspace]** button opens the workspace menu. Press **F5** to launch
the checkout preview for the background session’s checkout. Closing the
preview returns to the same mode and row. **Shift+F5** edits the launcher
command.

### Choose a project

Type part of a project name or its local root folder name. The first character
replaces the tree with matching names and local paths. Matching ignores case.
For example, a project named `Atlas-API` checked out in `~/work/backend` matches
both `api` and `back`. Parent paths, branch names and session titles do not
contribute to a match.

The filter includes known projects beyond the current tree and its collapsed
branches. Each local Git repository appears once, including repositories with
no sessions or remote. Separate clones appear separately. Outside Git, a
recorded session working directory can supply a candidate. A candidate with
only archived sessions appears when archives are shown.

Use Up and Down to highlight a folder or project and Enter to open the
workspace in Sessions. Session rows remain visible in the directory tree for
context, and navigation skips them. Use Right to expand a folder with children
and Left to collapse it or move to its parent. Backspace edits the filter.
Escape cancels an unconfirmed selection. Projects stays visible when there is no active session terminal or no open workspace. With the filter clear, **?** opens Actions.

### Workspace shortcuts

| Shortcut | Alternate bindings | Destination |
|---|---|---|
| Alt+backtick | Ctrl+Shift+backtick / Alt+Shift+backtick | Activity |
| Alt+1 | Ctrl+Shift+1 / Alt+Shift+1 | Projects |
| Alt+2 | Ctrl+Shift+2 / Alt+Shift+2 | Sessions |
| Alt+3 | Ctrl+Shift+3 / Alt+Shift+3 | Git |

The top border shows the available Projects, Sessions, and Git tabs.
Sessions lists the current workspace’s conversations. Git shows the current
repository across its worktrees. Before a workspace opens, the Sessions and
Git shortcuts take you to Projects. A plain folder workspace has Sessions
available, and Git becomes available when you open a repository.

Use the Alt shortcuts from any mode or the coding terminal. Pressing the
current mode’s shortcut again keeps it open. **Esc** returns to Projects when there is no active session terminal or no open workspace.
With both present, **Esc** returns focus to the terminal. Terminals that
report Alt press and release show a shortcut number before each available tab label
while Alt is held. Tab and Shift+Tab move between controls. An open dialog
handles its own input.

- A plain **backtick** performs the **Escape** action in Workspace and its
  dialogs. It types a literal backtick in text fields and in the coding terminal.
  Escape dismisses a child dialog. With a terminal underneath, Escape
  closes Workspace and restores terminal input.
- Workspace tab selections and scroll positions survive toggles and terminal resizes.
  Dialogs belong to the area that opened them: toggling preserves unfinished
  forms in both areas. Background operations continue and their results return
  to the originating area.
- Page Up / Page Down move by one visible page in lists, search results, and pickers.
  Home / End select the first / last item.
- A hollow **Working changes** node appears directly below each dirty checkout’s
  heading in the commit’s section.
  Select a node to show its **Path**, **State**, and **Changes** table in the details pane. On a narrow terminal, press `Enter` or `i` to open the table in a dialog.
  **Tracked** and **Untracked** start expanded, with file counts and recursive change totals on directory rows.
  **Ignored** starts collapsed. Open a directory to list its ignored files by name and path. Reopen it or press Refresh (`r`) to update its listing. Refresh also detects edits to tracked files inside ignored directories. Ignored files show a dash for changes and do not contribute to the graph count.
  Click a section or directory, or select it and press Return to toggle it. Right expands it and Left collapses it. Each heading keeps its fold state during refresh.
  Green additions and red removals compare each file to HEAD. Staging labels are color-coded.
  Use Up and Down to select a file and see its full checkout-relative path below the tree. Renames show both paths there.
  In the split view, press `Enter`, `i`, or `Tab` to focus the pane, then press `Enter` on a changed file or click it
  to see its diff. Use `←` or `→` to switch between a file’s patches. `Backspace` returns from the diff to the file list. When a selected
  checkout becomes clean, the node disappears and selection moves to its HEAD.
- Git Worktrees anchors the default branch's first-parent history in the leftmost
  graph lane and colors that lane and its branch label cyan. Other graph lanes use
  the remaining colors. Detection prefers local `main`, then `master`, then
  `origin/HEAD`, then an unambiguous default from other remote HEAD refs; a matching
  local branch takes precedence over its remote-tracking ref. This uses local Git
  metadata without fetching. If no default is identifiable, the usual graph layout
  remains. Commit order and checkout HEAD following are unchanged.
- In Git history, Page Up / Page Down move by a page of commit and session rows.
  Ctrl+Up and Ctrl+Down jump to the nearest merge commit above or below the cursor.
  Above the last merge, Ctrl+Up continues to the nearest unmerged local branch tip.
  Ctrl+Down loads older history as needed. The cursor stays in place when there is no target.
  Home / End select the first / last loaded item. Approaching the end loads more
  history. Left or `h` scrolls left; `l` scrolls right. Manual movement stops HEAD
  following; `f` resumes it. Selecting another worktree or its checkout
  root follows HEAD automatically.
  The top-right `↑` border marker indicates rows above the preview; the
  bottom-right `↓` indicates rows below it or more history available to load.
- Git opens with history focused. When both panes fit, the selected commit appears
  on the right. Branch and session rows show their related commit. The pane keeps
  the chosen tab as you browse, and each new commit starts at the top of that tab.
  Tab or Shift+Tab switches focus between panes. You can also click a pane or drag
  the divider to resize it. Enter in the commit pane copies the full hash.
- When only history fits, press `i` on a commit to inspect it in a dialog.
  Escape returns to the same row. Widening the terminal restores the split
  with history focused.
- The commit pane and dialog start on **1 Files**, which lists the changed
  paths and change statistics. **2 Info** shows the commit message, and
  **3 Details** shows the full metadata. Select a tab by number, with Left/Right,
  or by clicking it. Up/Down, `j`/`k`, and Page Up/Down scroll the content.
  Use the `⧉` beside the hash to copy the full hash or the footer copy control
  to copy all details. The `y` and `c` shortcuts copy the hash and details respectively.
- Open sessions appear beneath their worktree's HEAD commit, including
  sessions in the main project folder and subfolders. Rows show the title and
  status, with worktree labels when several worktrees share a commit. Waiting
  sessions appear first, followed by Error, Reviewing, Finished, Running and Idle. Newer
  sessions come first within each status. Activity updates without reloading Git.
- Highlighting a Git session keeps the background terminal visible beneath the menu. Activate the row to switch sessions.

- Select a local or remote-tracking branch and press Enter to copy its name.
  Click a branch row to select it, or double-click to copy it.
- Enter on a Git session row resumes the session in its own working directory,
  or offers relinking if its folder is missing. Enter on a commit selects its worktree folder,
  offering a chooser when multiple worktrees match, then opens or browses sessions for that worktree. Session rows appear as their
  HEAD commits become available in loaded history.
- Enter on a Sessions result resumes it or offers relinking when its folder is missing.
- **New session** opens the checkout chooser for a Git workspace.
- In Sessions, select **New worktree** at the bottom right to start from the opened checkout’s HEAD. The button is disabled when worktree creation is unavailable.
  In expanded Git history, **w** starts from the selected commit when available.
- To move the selected session, choose **Move session** from Actions. Pick an existing destination,
  press Enter to preview, then Enter again to confirm. Escape cancels before execution. If background
  commands block the move, Tracr lists them and offers **Stop listed commands and
  retry move**, Refresh, or Cancel. Cancel is selected by default. Stopping commands
  can interrupt builds or servers; only explicitly reviewed commands are stopped.
  The move is retried only after fresh relocation checks pass. An unknown command
  state offers Refresh without a stop action. “Idle” describes agent activity,
  not whether background commands remain. If Codex still reports the session
  loaded after release, a Retry/Cancel dialog keeps the approved destination.
  Retry repeats all relocation checks; it does not force-detach clients or retry
  automatically. You can retry even if you already closed the client.
- Choose **Inspect/recover relocation** from Actions to inspect or recover an unfinished relocation or folder move. Only shown and enabled
  when unfinished work exists. Recovery never recreates the old folder.
  If an older move already placed both chats at the destination and saved them
  as read-only, **Keep read-only permissions?** lets you verify the existing
  move. **Resume relink** keeps both chats read-only. Cancel leaves recovery pending.
- Sessions opens with search focused. Type in the field or the results to filter
  by title, ID, path, provider, or branch. Ctrl+U clears the query. Down from
  search selects the first result, and Up from the first result returns to search.
  Enter or a double-click opens a session in its own checkout.
- With an empty query, results include sessions across the workspace’s checkouts.
  Each row shows status and title, then worktree and time since the last update
  when space permits.
- Press **?** in search or results for Actions. Choose **Session information** to
  inspect a session, **Show archived sessions** to include archives, or
  **Refresh sessions** to reload the list.
- `?`: open the grouped action menu. Up/Down or `j/k` selects a command; Enter
  closes the menu and runs it. Unavailable commands show a reason and remain
  disabled. Esc or `?` closes without changing the browser. Page Up / Page Down move
  one page in the menu. Home / End select the first / last command.
- Ctrl+C quits while browsing.

Every search term must match. Folder search includes sessions recorded in
the selected folder and its subtree. Linked worktrees belong to their owning
project in this hierarchy, even when stored elsewhere on disk. Select the filesystem
root to search all sessions, including conversations with no recorded directory.
Moving between directories preserves your query.

**Deep search**

Tab moves from search to **Deep search**, the results, **New session**, and
**New worktree**. On the toggle, press Space or Enter. Clicking the toggle
keeps search focused so you can continue typing. Deep search includes
your messages, proposed plans, and final Codex replies, alongside the usual title, folder, session ID, provider, and branch.
Tool output, reasoning, and progress updates are excluded. Older completed turns
without final-answer markers use their last unmarked agent reply.

Deep search uses the same directory selection. Matching ignores case.
Results show a matching excerpt. Press Enter to open the selected session.

Content loads in the background only for a nonempty deep-search query. Progress
and unavailable-history warnings appear above the results. Content is cached
only while Tracer runs; refresh clears the cache. The toggle is remembered during
the current run and defaults to off on launch. Claude content search is not yet
supported.


Live activity appears beside session titles. **Running** is green and
**Approval** or **Input** is orange. Projects, Git, and the **Activity panel**
show the same status for each open session.

Each session status shows a spinner while the agent is working, `?` when it
needs input or approval, and `!` on error. A `✓` marks an unseen reply and
stays **Finished** when you switch windows or sessions. When you return to
the controlling terminal, **What to review** shows the latest completed reply
when available. Scroll with the arrow keys, Page Up, Page Down or the wheel.
Press **Esc** or **Return** to mark it read across all windows and go back to
the chat. You can still switch windows or use the Workspace and Activity
shortcuts without marking it read. Replies that finish while you're watching
the conversation skip this menu.

In a Git checkout, **F5** marks the reply read and runs an approved preview.
If the command needs approval, Tracr shows the launch details first. If no
command is configured, F5 opens setup. **Shift+F5** marks the reply read and
opens the command editor. Opening the Finished menu alone never runs a command.

A pulsing light green `▶` marks an active F5 review.
Idle sessions show `○` in the UI. The window title omits the idle circle.
The main chat and its attached side chats share a working spinner in the
window title while any of them is running. The selected chat’s input,
approval, error, review and unread reply indicators take priority.
Spawned subagents keep their own status.

Tracr checks each configured Codex home for live activity every two seconds.
It reads the shared daemon's status and checks active local writers for standalone
turns and unanswered input requests. Tracr also tracks the sessions it opens
across its windows.
**Idle** means Codex still has the session open and is shown in pale yellow.
**Unloaded** means the latest successful check found it released.
Closing a Codex window may leave a session idle briefly before Codex releases it;
tracr tries to release detached idle sessions while the folder-move dialog is
open and after you confirm an individual relink. Sessions still attached to another client remain protected;
close that client and retry. Running or waiting sessions cannot be moved. Session details explain availability.

With a session selected in Sessions, Git, or the **Activity panel**, choose
**Stop session** from Actions. Delete also works with the results list focused.
Git and Activity also accept **x** and **Shift+U**. In Projects, Delete on a
folder with open sessions opens Activity. Select the session there and press
Delete to stop it. This action
authorizes Tracr to interrupt its active turn, stop its background commands, and close its
Tracr-managed terminal as needed.

Each session row shows the current Stop step. Press **i** on a pending row, then
**s** to cancel the remaining work. Activity briefly shows **Stopped** after
verification. When that row disappears, Activity keeps your selection or selects
the row above it, falling back to the row below if needed.

**Still running** means Tracr found remaining activity. **Unverified** means
Tracr could not confirm the outcome. These results stay available in Activity,
even if the session leaves the live list. Press **i** for details and **d** to
dismiss the result. To retry, close the details and press **Delete** on the row.
Each retry starts a fresh review. Refreshing the list never retries Stop.

Stopping a parent includes its descendants across worktrees, even if the parent
is unloaded. Stop interrupts their active turns, including approval waits, and
ends reviewed background commands. Select a child to stop only its subtree.
Each row reports its own outcome. Stop checks the runtime, terminals and writer
before reporting **Stopped**. Saved conversations remain available to reopen.

Tracr checks the session and permissions before closing a managed terminal.
It then requests release once. If Codex retains a saved idle session, Tracr
can temporarily archive and immediately restore that conversation. It first
rechecks the runtime, writer, saved location, parent, permissions and work.
Tracr records the recovery information before archiving. If interrupted,
reopen Tracr with the same Codex home. Startup checks the record and restores
an archived conversation without repeating Stop. If verification fails, check
the archived conversation in Codex before trying again.

On Linux, Delete and relocation use the same checks for standalone Codex
clients. If an idle client holds a parent and side chat, Tracr lists both
before requesting exit. Save any unsent input first. A shared process alone
does not establish a family relationship. Tracr checks native links, helpers,
activity and lock ownership again before sending one exit request. It then
checks process exit and writer release, including internal guardian locks.
A reconnect or changed owner requires a fresh review.
No background retries run after Stop ends.

If the shared Codex daemon retains a writer, Tracr can offer **Restart shared
daemon** after checking support and listing affected sessions, active turns and
commands. Review the list carefully. Restart can interrupt unrelated work.
Cancel to leave the daemon running. Confirmation triggers a fresh check and
any change invalidates approval. If verification fails, close the owning Codex
clients and retry Stop.

If closing a terminal also requires closing other chats, Tracr lists those chats and
the work that would be interrupted. Choose **Stop both chats** or **Stop all N chats**
to approve the listed group, or cancel to keep them running. If the group or its work
changes, review the updated list before confirming. A chat in its own terminal can
be stopped independently. If Tracr cannot complete a stop, the affected row shows the reason.

In Sessions, choose **Stop sessions…** from Actions to review stopping the open
sessions in that folder and its displayed descendants. Saved conversations stay in folder
history and return to the open lists when reopened.

The footer reports when the shared daemon is unavailable and retries every five
seconds. Sessions with no verifiable runtime state may show **Status unknown**.
Approval waits and runtime errors require a report from Codex's daemon or a
terminal hosted by Tracr.
Metadata browsing and `tracr list` still work.

Choose **Recover unlinked or unknown sessions** from global Actions to see
conversations whose directories are missing or unknown. Recovery is available
before and after opening a workspace.

Refresh retains old results while new pages load; failed sources remain visibly
incomplete. A successful refresh removes records no longer listed by that source.
Each Workspace tab has its own actions. The focused panel’s border shows **? Actions**
(or **?** when narrow), opening its actions and shortcuts. Current-tab actions come
first, including item navigation, with available actions above dimmed unavailable
ones. A divider separates these from **Global** actions such as switching panels,
Activity, session search, refresh, and quit. Type to filter by action name,
section, or shortcut. All typed terms must match. Backspace edits the query and
Ctrl+U clears it. Use arrows, Page Up/Down, or Home/End to select an action.
Enter runs an available action. Escape clears the filter when it contains text
and closes the menu when it is empty. Press **?** to close the menu at any time.
Unavailable actions explain why they cannot run. Each opening starts unfiltered,
and the Workspace menu preserves its own search state when you switch areas.

Choose **Keyboard shortcuts** from Actions to edit bindings. Type to filter by
description, context, or key. Select a row and press Enter or click **Change**.
**Replace primary** changes the main shortcut. **Add alternate** keeps the
current shortcuts and captures another. Escape cancels capture. When another
command uses the key in the same context, **Move key** transfers it.

Each edit saves immediately in the active Tracr config, normally
`~/.config/tracr/config.toml`. For example, these bindings let either
Alt+0 or Ctrl+Space open the Workspace menu, including while coding:

```toml
[keybindings]
"drawer.toggle" = ["Alt+0", "Ctrl+Space"]
```

The first key is primary. An empty list unbinds the command. **Restore defaults**
removes its override and restores the shipped bindings.

Normal browsing reserves no shortcut footer rows. Feedback, diagnostics, and
focused-folder status use one row when needed. Press **Ctrl+B** to open Sessions.

In Sessions, choose **Session information** from Actions. In Git or the **Activity panel**, press **i** or choose **Session
information** from Actions to inspect the selected session.
Use arrows, PageUp/PageDown, or Home/End to scroll, **c** to copy, and **i**, Enter,
or Escape to close. Closing information returns to the selected session.

Information is grouped into Session, Location, and Technical details, with aligned
labels and wrapped values. Narrow terminals stack labels above values. The title
and copy controls stay visible while scrolling, and copying keeps your position.
Missing metadata reads “Not recorded”; uncertain states read “Unknown”.

Browsing never opens Info automatically. If a fresh resume check discovers a
changed destination, tracr stops the launch and opens **Session folder changed**
with both paths. Close that warning and press Enter separately in Sessions to
request resume again; the destination is checked again before launch.

Details are fetched separately after that source finishes discovery. When Codex
lists one folder but reads another, Session information shows both without silently
regrouping the session. Sessions shows how long ago each session was
last active, ordered from newest to oldest. Exact timestamps remain available
as local dates with a timezone in Session information, and as Unix seconds in CLI output.

Live discovery explicitly includes non-interactive and subagent source kinds
exposed by the tested Codex protocol, and pages active/archived inventories.
Internal Guardian approval-review sessions are excluded by their source metadata
from discovery, search, and folder counts. Ordinary sessions with the same title
and other subagents remain visible.
Backend-hidden attached threads are not separately traversed. Requests time out
after 20 seconds; quitting shuts down only app servers owned by tracr.
Press Enter in Sessions to resume an active Codex session in
this terminal. tracr checks fresh metadata and the working directory before launch.
If the destination changed since it was displayed, review it and press Enter again.
Escape cancels preparation. Archived sessions and fixtures remain browse-only.

Codex receives the selected source's `CODEX_HOME` and an explicit working directory.
Enter opens the selected session from the list or the **Activity panel**.
**Ctrl+B** opens Sessions. The background terminal keeps its dimensions and scroll position while browsing.

**Alt+F**, **Tab / Shift+Tab**, **Alt+arrow keys**, and **Alt+Enter** reach Codex
when coding owns input. Tracr dialogs retain their own Tab navigation.
In Projects, choose **Zoom into selected folder** from Actions to use it as the tree root, hiding ancestors
and unrelated branches. Its descendants and displayed worktrees remain navigable,
including worktrees outside that directory. The top-right edge shows the highlighted folder’s path. Choose **Zoom out of folder** from Actions to clear focus and keep the
current selection. Navigation outside the context through another panel clears
focus with a notice.

Focus is remembered separately for each launch folder (the explicit path, or the
current directory for plain `tracr`). A new explicit launch path starts focused
on that folder; a new plain-launch context restores the last visited folder with
the full tree. Clearing focus is remembered too.

Click a row in Sessions or Git to select it. Double-click it to run its Enter
action, or right-click it for Actions. In Projects, double-click a folder
to open its workspace and click ▸ or ▾ to expand or collapse it. Double-click a
picker row to activate it. Click a commit tab to switch between Files, Info,
and Details.

Click **[Workspace]** to open the menu. The coding terminal reserves one bottom row for Workspace and preview controls.

Click a dialog field to edit it, or press and release on a button to activate it.
Clicking outside a confirmation keeps it open. Scroll the list or report under the
pointer with the wheel. Click the scrollbar above or below its thumb to move one
page, or drag the thumb to a position. Scrolling preserves the selected row and
keyboard focus.

The coding terminal keeps its size underneath the Git view.

Codex image previews, including PNG files opened in its sidebar, can render
inside the coding terminal when Tracr runs directly in Ghostty or Kitty. The
feature requires terminal host protocol 8. If Tracr reports a host version
mismatch, finish the sessions on the older host and close its windows. Reopen
Tracr with the new build to start the updated host.

Up to 2,000 lines are kept per terminal. New output
keeps your reading position; typing or pasting returns to the live screen. An
indicator appears while viewing older output. CLIs that request mouse reporting
receive wheel events themselves; their alternate-screen behavior is respected.
Tracr dialogs block scrolling into the terminal behind them.

Keyboard input preserves modifiers and negotiates the child application's keyboard
protocol, including Ctrl+Backspace, modified navigation/function keys, and
press/repeat/release events. Legacy terminals retain their normal byte mappings;
keys intercepted by the desktop or outer terminal cannot reach Tracr. Each running
session keeps independent keyboard, paste, focus, and mouse modes.

Drag to select terminal text, double-click a word, or triple-click a wrapped logical
line. Hold **Shift** while dragging to select locally when the child captures the
mouse. Dragging past the top or bottom scrolls the selection through retained history.
**Alt+C** copies a selection; **Ctrl+Shift+C** also works if the outer terminal
forwards it. Copying is explicit and uses the desktop clipboard; **Ctrl+C** continues
to interrupt the child. Selections stay with their folder's terminal, but clear when
you type, resize, reset the screen, or the selected text changes or leaves history.


Each folder remembers its session view for the current Tracr run. Returning
to that folder restores its session list or the session you last displayed.
Parent folders and worktrees have independent views. **Ctrl+B** returns to
the folder’s history and keeps the session open. **Ctrl+C** still interrupts
Codex. Keyboard input follows focus.

Press **Alt+backtick** in the terminal or Workspace to open the **Activity panel**.
Projects are ordered by their most recent sent user message. Side chats and subagents appear one indent below their
parent, even across projects, and their input counts toward the parent’s project.
The Project and Worktree labels stay fixed while project names and their sessions scroll below. Linked
worktrees share the main checkout’s folder name. Each session shows its branch when
applicable and the age of its own last input at the far right. An em dash means the age is unknown.
Use **Up** and **Down** to select a running session and **Enter** to open it.
Press **Esc** to leave Activity. If there is no session terminal to return to, Projects opens.

**Session history** appears below the Activity list. The current session
appears first with a ▣ marker, followed by previous sessions in recency order.
Press **Tab** or **Shift+Tab** to switch sections. **Tab** followed by **Enter**
returns to your previous session. Use **Up**, **Down**, **Home**, **End** or
the page keys within either section. The history section shows up to three
rows at a time, with the same actions available as in the project list.

Each Tracr window or pane remembers its own previously controlled sessions
across projects for this run, most recent first. A session stays in its project
group and counts once. Stopped sessions disappear from history.

Projects shows open sessions grouped by location. Git shows them below
each displayed worktree’s HEAD. A new session joins these lists as soon as Tracr verifies its identity.

Projects, Sessions, and Git Worktrees group Codex side chats and subagents under their parent
conversation in the same checkout. Groups start expanded. Click the disclosure
or use **Expand child sessions** and **Collapse child sessions** in Actions to set the
group state for this Tracr run.

Select a Codex session and choose **Fork into worktree** from Actions. Choose an existing branch checkout and confirm its path to create
a new conversation with the original history. In Git Worktrees, detached
checkouts have their own headings and paths. Select a detached session and
press **m** to move its conversation to a branch checkout in the same repository.

Choosing a session in the **Activity panel** focuses the Tracr view that
controls it. Choosing that session from a Workspace tab also carries the menu
to the destination after focus succeeds. It opens above any existing menu or confirmation, with the
same tab, selected row, folder, query, and search options. Dismissing it
returns to the destination’s previous workflow. If the move fails, the source
keeps its menu and offers **Retry**. After a successful transfer, a source with an empty background opens a fresh Workspace menu. If the session is already under your control, you stay there. If the previous view switched away or closed, opening the
session locally reuses its running terminal and scrollback.

For a session controlled by another eligible view, open its Actions menu to
choose how to proceed.

- **Move to** focuses the existing view.
- **Swap Here** exchanges the sessions in the two views, including input
  control. A session behind Workspace, the Activity panel, or its Actions menu counts. From an empty
  view, the other view returns to its session list. The views stay in place
  and the sessions keep their scrollback and pending agent approvals.
- **Spectate here** opens a read-only view for watching, scrolling, and
  copying. Enter leaves input with the controlling view. **Swap Here** can
  take control from an empty view or exchange another controlled session.

If a jump fails, choose **View here** to watch while the other view still
controls the session. If it has switched away or closed, **View here** opens
the terminal locally with input control. Jump actions require a running
Tracr-managed session and an eligible destination. In environments without a
focus integration, opening a session takes control locally. An earlier view
can still watch or press Enter to take control back.

On Hyprland, jumps work between separate terminal windows on the same or
different workspaces and monitors, including fullscreen windows. They support
workspaces, tabs, and panes in one attached local Herdr client, including
focusing its enclosing Hyprland window. Terminal-emulator tabs, Omarchy
scratchpads, named Herdr servers, multiple attached Herdr clients, and remote
Herdr clients are outside this scope.

Quitting Tracr keeps its sessions open in a per-user background process.
Use Sessions, Git, or **O** in a new Tracr window to return to them. Choosing
**Stop session** ends the selected session. Exiting Codex also
returns its folder to the session list. Open sessions last as long as their
background process runs.

Opening an empty folder simultaneously in two Tracr windows shares the first
session. Choose **New session** to start another session.
Inside tmux with its default prefix, press
Ctrl+B twice to send the background shortcut through to Tracr. Ctrl+C belongs to Codex while its terminal is
focused.

Resume and inline PTY checks (no real sessions or inference):

```sh
python tests/fixtures/app-server/resume_check.py target/debug/tracr
python tests/fixtures/app-server/inline_check.py target/debug/tracr
python tests/fixtures/app-server/terminal_share_check.py target/debug/tracr
python tests/fixtures/app-server/drawer_check.py target/debug/tracr
```

Native shared-session acceptance (disposable Codex home and local scripted model;
no account credentials or external model inference):

```sh
python tests/fixtures/app-server/shared_check.py target/debug/tracr /absolute/path/to/codex
```

The native check exercises terminal sharing in PTYs without a desktop focus
integration. The latest attachment controls input and terminal size. Quitting a
window leaves the terminal running, and confirming closure closes it for all
viewers. A newly attached window can answer an existing Codex approval. The optional
`./scripts/check.sh --codex /absolute/path/to/codex` run includes this check.

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
python -m unittest discover -s tests -v
```

Rust integration tests include a Python fake app server, a 20-second RPC timeout
case, and pseudo-terminal checks for quit, Ctrl-C, and SIGTERM restoration. They
require Python 3 on PATH. Layout tests cover normal, narrow, and tiny terminals.
The pseudo-terminal helper has passed against the compiled binary. The full Rust suite and normal-terminal real-Codex acceptance pass. Release musl
artifacts require their own verification; broader terminal/version coverage remains
release work.

## Dialog controls

Dialogs share padded frames, bordered text fields, and a fixed bottom action row.
The focused control has a stronger border or highlighted button. Tab/Shift-Tab
moves between controls; Enter advances through form fields and activates a focused
button. Space also activates buttons. Search, action lists, and harness selection
retain Enter-to-open/run behavior. Escape cancels, closes, or returns to editing
according to the current step.

Long content scrolls independently of the action row. Copy feedback and progress
stay above the buttons. In small terminals spacing is reduced; an explicit resize
message appears when controls cannot fit. Running file/session mutations retain
their existing cancellation restrictions.

## Move worktree sessions before closeout

Run from the surviving checkout. Use the original configuration and all configured
Codex homes. The destination must be an existing directory outside the source
subtree. The source can already be missing.

```sh
tracr move-worktree-sessions --from /project/.worktrees/topic --to /project --dry-run --json
tracr move-worktree-sessions --from /project/.worktrees/topic --to /project --json
```

Review the first command's `sessions`, `families`, process notes and transcript
effects before running the second. Both commands return schema 1 JSON. Discovery
checks active and archived listings, hidden rollout identities, the loaded
session inventory and pending moves. It requires a reachable shared daemon for
each configured source. An unsaved conversation under the source blocks closeout.
A missing or inaccessible inventory produces an error.

Tracr previews every family before the first move. It processes parents before
children and the family containing `CODEX_THREAD_ID` last. Active child work
requires separate review. The command never approves stopping work or closing
clients. A child whose parent must move first cannot be sent independently to a
different destination.

Each family has a durable recovery record. If a later family fails, earlier
verified moves stand. Inspect `reason`, `session`, `operation_id`, `completed`
and `recovery` when present. Use [CLI recovery](#recover-an-interrupted-session-move)
for the affected operation and repeat the preview. A retry discovers what remains.
A preview operation ID only becomes recoverable once execution saves a checkpoint.

Require exit zero, `complete: true`, no error and status `moved` or
`already_at_destination` for execution. Tracr rechecks the original identities,
destinations and archive states and rejects new references. An empty source
returns `already_at_destination`. Immediately before removal, repeat the dry run
and require `preview` with an empty `sessions` array. Check remaining processes
and Git state separately. The command leaves Git refs and checkout files in place
apart from reviewed transcript effects.

## Move a session from the CLI

Use the exact native ID from `tracr list --json` (`session.key.native_id`) and an
existing destination directory:

```sh
tracr move-session SESSION_ID /path/to/main-checkout --from /path/to/worktree
```

For individual moves, use `tracr list --json --include-archived` to find
saved side chats, including ones hidden from Codex’s ordinary list. Each side
chat has an `attached_to_thread_id` in the same source. For a running parent,
preview the family together before moving it.

```sh
tracr move-session PARENT_ID /path/to/main-checkout --from /path/to/worktree --family --live --dry-run
```

Check `family_review` for session IDs, destinations, transcript changes and any
temporary archive actions. Repeat without `--dry-run` to move the parent first
and then its descendants. Children in separate accessible checkouts stay there.
If a side chat or agent has active work, review the listed turns and commands.
To approve interrupting them, replace `--dry-run` with
`--stop-blockers TOKEN` using the preview’s `stop_blockers_token`. Run the
move from the parent or a separate terminal. Tracr refuses to interrupt the
calling child identified by `CODEX_THREAD_ID`. Changed work or ownership
requires a new review. Tracr verifies the child is idle and its old writer is
gone before resuming it at the destination. Use the workspace or [CLI recovery](#recover-an-interrupted-session-move)
for an interrupted family move.
A directly selected side chat can follow its parent once the parent is at the
destination. Omit `--live` for that child. After moving, verify each ID, folder
and archive state with a fresh listing.

### Review clients left in the old directory

Check `process_review` in the JSON preview, including for `--family`. On Linux,
Tracr checks the old directory and its descendants for processes owned by your
user. A process can keep its old working directory even after Codex verifies the
new session directory. Moving leaves these processes running by default.

When Tracr can verify dedicated hosted clients against its terminal host and the
shared Codex writer, the preview includes `end_clients_token`. To disconnect
those clients, repeat the same move with `--end-clients TOKEN` in place of
`--dry-run`. The workspace move review offers the same choice with **e**.
Save unsent input first. Tracr verifies the move and rechecks each client before
requesting exit. It never signals the shared daemon, unidentified helpers or
the caller. A changed client requires a new review. Resume the session at its
destination yourself so you can choose the controlling terminal.

Read `process_result` separately from the saved move status. Check any remaining
processes before removing a worktree. On systems without Linux process
inspection, check the old directory manually.

### Verify a branch closeout

This is the interface for a branch-closing skill. Resolve the main checkout through Git. Move and verify associated conversations
before merging. For the running closeout conversation, pass `--live`. Interactive
worktree launches and resumes from Tracr start the local Codex daemon if needed. Use the current conversation's known ID; do not guess
from titles or select the newest session. `--from` guards against moving a session
that has changed directories, while allowing retries already at the destination.
The command updates the session's directory association. Pass the path to a
checkout as the destination.

Tracr checks whether the shared Codex daemon owns the session. For attached
idle and active sessions, it validates the daemon and native responses and updates
native settings without interrupting the turn,
releasing the owner, or launching another model turn. History, identity, archive
state, model and supported permission settings are preserved. Tracr verifies the
runtime directory/root, native read, and database listing before reporting
`moved`. Both legacy and paginated history are supported. A single local runtime
root and verified legacy read-only/workspace-write or built-in `:read-only` /
`:workspace` permissions are required; custom/full-access profiles, explicit extra
writable roots, multiple environments and archived sessions are rejected.

Existing shell processes retain their working directories, and a running turn or
client may retain earlier instructions and explicit tool paths. Perform the move
as the final branch-closing operation; use explicit main-checkout paths for any
remaining commands. This command does not promise to transfer an already-running
shell or refresh a client's project/sidebar association. Native session-directory
listing is verified; project-root associations are unchanged.

If the daemon is unavailable or has no owner for the session, Tracr uses Codex's
exclusive writer and preserves archive state. If another client holds that
writer, close the session in that client and retry. Scripts can use `--live` to
require daemon ownership before starting a move.

Add `--dry-run` to validate the proposed move. Tracr checks ownership again
on execution, when an exclusive writer may still be required. Global
`--config`, `--codex-home` and `--codex-bin`
select the same sources as other commands. Ambiguous IDs and incomplete discovery
fail before the move; use an explicit `--codex-home` when selecting among sources.

JSON output has `schema_version: 1`, `status`, `session` (the discovered metadata
before the move), `destination` (canonical path), `journal`, and `error`. Status is
`preview`, `moved`, `already_at_destination`, `rejected`, or `unresolved`.
Exit 0 means success/preview, 1 means rejection or unresolved/error, and 2 means
invalid arguments. An `unresolved` move may have applied. Check the reported
journal and `tracr list --json`. Retrying an unfinished live move with the same
paths verifies the saved destination without sending another update. If readback
still disagrees or the journal records a conflict, the move stays unresolved.
Live journals are private files under the Tracr state directory's
`live-relocations/`. The workspace also offers recovery with `u`.

### Recover an interrupted session move

A blocked `move-session` can return a `recovery` object with a command and
operation IDs. Keep the original configuration, state directory and Codex
homes. Use the operation ID from the list, which can differ from a session ID.

```sh
tracr recover list
tracr recover preview ID
tracr recover resume ID --review TOKEN
```

- `list` reads pending journals locally. A family owns its nested moves.
- `preview` checks native state without changing the journal. Inspect the
  source, destinations, members, archive state, transcript changes and active
  work. A family member can already be at its destination when the last
  acknowledgement was lost. The preview shows current directories alongside
  recorded progress.
- `resume` uses the preview's `review_token`. Tracr checks the operation again
  under the move lock. A changed review requires another preview. Live recovery
  verifies the saved update without repeating it. Exclusive recovery acquires
  the native writer. Family recovery continues from recorded checkpoints.

Confirm scope before resuming a move from a different project. If
`stop_blockers_token` is present, wait for the work to finish and preview again,
or explicitly approve interrupting those turns and commands with
`--stop-blockers TOKEN`. Only pass `--keep-read-only` when
`keep_read_only_required` is true and retaining the reviewed permissions is
acceptable. Recovery never takes replacement paths or closes unrelated clients.

Successful schema 1 JSON reports `listed`, `preview` or `recovered`.
On failure, inspect the error and preserve the journal. Use the workspace for
unfinished folder moves and worktree discards. After recovery, verify the ID
is absent from `recover list` and check paths and archive states in a complete
`tracr list --json --include-archived` result. Preview any previously blocked
move again before retrying. Check for remaining writers before removing a checkout.

Native acceptance (disposable homes, local scripted model, no credentials):

```sh
python3 -B scripts/check_codex_stop.py --codex /absolute/path/to/codex --tracr target/debug/tracr
python3 -B scripts/check_codex_live_move.py --codex /absolute/path/to/codex --tracr target/debug/tracr
```

To reproduce the original failures on Linux, use the current test script
with executables built from the revisions below. The checks use Codex CLI
0.177.4, disposable homes, real PTYs and a loopback model. The baseline
mode requires the specific failure and checks its effects independently.
The normal run above requires successful release and retained history.

```sh
mkdir -p .tmp
fixtures=$(mktemp -d .tmp/stop-baselines.XXXXXX)
for rev in 9616533 aa34bfe 410118e; do
    mkdir "$fixtures/$rev"
    git archive "$rev" | tar -x -C "$fixtures/$rev"
    cargo build --locked --manifest-path "$fixtures/$rev/Cargo.toml" --target-dir "$fixtures/$rev/target"
done
codex_bin=/usr/lib/openai-codex/bin/codex
python3 -B scripts/check_codex_stop.py --codex "$codex_bin" --expect-regression --tracr "$fixtures/9616533/target/debug/tracr" --case unsaved
python3 -B scripts/check_codex_stop.py --codex "$codex_bin" --expect-regression --tracr "$fixtures/aa34bfe/target/debug/tracr" --case legacy
python3 -B scripts/check_codex_stop.py --codex "$codex_bin" --expect-regression --tracr "$fixtures/410118e/target/debug/tracr" --case delete-shared --case untrusted --case command --case boundary
python3 -B scripts/check_codex_stop.py --codex "$codex_bin" --case untrusted --interrupted-by "$fixtures/410118e/target/debug/tracr"
```

The unsaved case keeps a second app-server's blank thread open. The legacy
case checks for a daemon writer left behind after the terminal exits. The
shared case checks the standalone CLI and both chats. The untrusted case
recreates the home-to-project move and the subsequent recovery error. The
command case checks that Codex appended the reviewed exit record, preserved
all prior items and left a second active turn running. The boundary case
creates a side chat whose ID and saved header straddle a second boundary.
It checks that the original creation time and the exact saved timestamp
identify the same conversation after resume.

## Relink or relocate a session

Select the session and choose **Move session** from Actions.
The destination tree includes known projects and their linked worktrees, including
checkouts stored outside the project directory. The picker starts at the session’s
folder when available, then its project, or the top of the tree.

- Use the project filter to narrow the tree. Up and Down highlight rows and show
  their full paths. Left and Right collapse and expand folders.
- Press Enter on a destination to review the move. With the mouse, select a row
  and choose **Review move**.
- Tab from the tree to **Enter path** to type or paste an existing directory,
  including one outside the tree. Relative paths resolve from Tracr’s launch
  directory. Check the displayed path and press Enter to review it.
- A missing or inaccessible destination leaves the picker open for correction.
  From the review, **Back** or Esc restores the selection, filter and path draft.

On Linux, an idle standalone Codex client may hold the session open. Tracr
offers **Close standalone client** when it can verify the client, its helpers
and the conversations it holds open. The review lists any idle side chats or
agents that share the client and will move to the same destination. Closing
the client closes them too. Save any unsent input first.
**Back** is selected by default. Tab to the close action and press Enter to
approve one exit request. Tracr checks that the client exited and released the
writer for each listed conversation before showing the separate move confirmation.
New work or a change of ownership invalidates approval. A client holding
unrelated conversations or unverified processes must be closed separately.

The review shows the selected conversation and its saved descendants. Each row
shows its relationship, current folder and destination. Children in the parent's
original folder and children with missing folders follow their parent. A child in
another accessible checkout keeps that checkout. Selecting a managed child
directly opens a review showing its immediate parent and inherited destination. Selecting a parent already
at the destination can repair children left in a retired worktree. If the immediate parent is archived, start the review from that parent so its temporary restoration and affected children are visible.

Choose **Stop and relink** to approve the listed changes. Tracr moves parents
before children. Ordinary loaded sessions move through the daemon that owns
them. For a managed child, Tracr stops the reviewed turn and background commands,
temporarily archives the child to unload it when necessary, and resumes its
original ID in the destination. Originally archived members return to the archive
after their descendants finish. New work that would need stopping requires
another review. After verification, Tracr reports the destination and returns to
the workspace or recovery view where you started.

Tracr verifies the persisted directory, ownership, and supported permissions.
The review supports legacy and paginated history with a verified single local
workspace root and supported read-only or workspace-write permissions.

To test built-in-profile support from this checkout, run `./dev.sh .`.
Restarting an older installed binary does not load these source changes.

Failures remain in a **Couldn't relink session** dialog until you press Enter or
Esc. The dialog explains whether tracr left the folder unchanged. If an operation
may have changed the folder, **Relink needs recovery** directs you to close the
dialog and press `u`. Up/Down scrolls long explanations; technical details are
included below the session and destination. Press `c` to copy the complete message
as plain text, with paragraph breaks but no dialog borders or visual line wrapping.
The dialog reports copy success or failure and stays open. Clipboard support uses
`wl-copy` on Wayland or `xclip` on X11; if the required utility is missing, tracr
names it in the error message. Rejected attempts are recorded
separately from completed moves and do not appear as unfinished recovery work.

Relinking changes Codex's persisted directory through its API. Database-only
listing reflects the current folder; clients using Codex's default rollout listing
may still display the original folder. Historical messages are not rewritten.
tracr does not move files, create destinations, or update project-root associations.
The original folder may still exist or be missing. Selecting the same directory
also checks descendants for needed moves. Use **Move folder** below to move files
and descendant sessions together.

Tracr stores each family under `family-relinks/OPERATION_ID.json` in its state
directory, which defaults to `~/.local/state/tracr`. Existing `family-relink.json`
journals resume in place. Pending operations reserve their members and overlapping
folder mutations. Independent families can share a destination. The coordination
lock serializes active writes. Press `u` to cycle through recoveries, or use
[CLI recovery](#recover-an-interrupted-session-move).
Escape cannot abandon a running mutation; forced termination leaves a journal.

See [relocation compatibility](docs/codex-relocation-compatibility.md) for the native
mechanism, supported permission profiles, and validation. Built-in profile checks cover
the production implementation and its real-Codex acceptance cases.

When moving a session from a detached checkout in the Git view, choose a branch
checkout of the same repository. This restriction also applies to **Enter path**.

## One-command verification

Run `./scripts/check.sh --offline` for cached-dependency checks, or
`./scripts/check.sh` to allow locked dependency fetching. Add
`--codex /absolute/path/to/codex` for isolated real-Codex acceptance without inference.
The verifier reports passed, failed, and blocked stages and retains logs. See
[validation status](docs/validation.md) for current blockers and coverage.


## Launch a checkout preview

Press **F5** in an active Tracr agent terminal to run a preview from that Git
checkout’s root. If there’s no command yet, Tracr opens **Set up preview**.
Enter an executable and its arguments, then choose **Save & launch** or **Save**.
Use quotes for paths or arguments with spaces. Tracr passes the arguments
directly to the executable.

**Shared project** saves the command in `.aiproj/launcher` in the current checkout.
Review and commit it like any project file. New worktrees inherit it from their
starting commit. The extensionless launcher file uses TOML.

```toml
command = ["./scripts/preview", "--open"]
```

**This checkout only** saves an override in the active Tracr config. Both
choices take effect immediately. In normal mode, press **Shift+F5** to edit the current command.
With a checkout override active, choose **Use shared command** with Ctrl+D to
clear the override.

```toml
[preview_overrides."/home/me/project/.worktrees/my-branch"]
command = ["./scripts/preview", "--open", "--port", "5174"]
```

To configure a worktree from an agent or script, run `tracr preview set` and
pass the executable and each argument after `--`. Quote arguments containing
spaces the same way you would when running the command directly.

```sh
tracr preview set -- ./scripts/preview --port 5174
tracr preview set --worktree /path/to/checkout -- ./scripts/preview --port 5174
```

Without `--worktree`, Tracr uses the checkout containing the current directory.
The command saves a **This checkout only** override in the active Tracr config
and prints the resolved worktree and saved argument array as JSON. Use
`--config` to select the same configuration file you use to open Tracr. After
saving, tell the user to press **F5** to review and approve the command.

**Save & launch** approves the command for the current Tracr run. When F5
finds a command that still needs approval, **What to review** shows the latest
completed Codex reply when available. Scroll to **Launch details** for the
checkout, exact command, and approval scope. You can launch while the notes load.
Shared approval applies across the repository’s checkouts. Override approval
applies to its checkout. Changes to the argument list or executable require a
new approval.

The command handles building, readiness, and opening the app. Keep the
launcher in the foreground for the whole review and keep its workers in the
same process group so Tracr can stop them. Each Tracr instance manages one
preview.

While the preview is open, Tracr shows the checkout path and the latest
completed Codex reply when available. **Preview output** appears beneath
**What to review** and shows **Waiting for output…** until the command prints
text. Use **Tab** or **Shift+Tab** to switch panes, then the arrow or page keys
to scroll. You can also scroll each pane with the mouse. Output follows the
latest line until you scroll up. Scroll back to the bottom to resume following.

Escape returns to the previous view
and leaves the preview running, clearing **Reviewing** for that session.
F5 reopens the review and attempts to focus the application on Hyprland.
If you move the session to another checkout, the window title, F5 and Shift+F5
follow the session once Tracr receives its new directory. If a preview is still
running in the previous checkout, choose **Stop and continue** to switch to
the new checkout’s review or editor. **Cancel** keeps the old preview running.
Switching to another application leaves Reviewing active. If the agent needs
input or approval, or reports an error, the review steps aside so you can
respond. It returns automatically when the interruption clears, without
changing desktop focus. Inside the preview, press
F5 or select **Stop preview** to stop its process group. Removing the checkout
or quitting Tracr also stops the preview.

After a normal exit, Tracr briefly shows **Preview complete** when you return
to the terminal. When the command fails, Tracr shows the end of its output with
**Retry** and **Edit command**.

## Create a Git worktree

In **Sessions**, select **New worktree** to start from the opened checkout’s HEAD. In expanded **Git history**, use **w** or **Create worktree
from selected commit** to start from the highlighted commit. Both actions open
the same dialog and show the source checkout and exact starting commit.

Enter a new branch name and review the destination. By default, tracr suggests
`<main checkout>/.worktrees/<branch>` even when creating from another worktree.
For example, `feature/login` creates `.worktrees/feature/login` under the main
checkout. The suggestion follows the branch name until you edit the destination.
Custom paths may be absolute, `~/…`, or relative to the source checkout root.
Tab/Shift-Tab switches controls; Ctrl-U clears a field. Enter advances from
New branch to Destination, then focuses **Create worktree**. Enter on
**Create worktree** validates the inputs and creates the worktree directly.
Escape cancels before creation starts. Creation itself cannot be cancelled through the dialog.

Opening the dialog fixes the starting commit: later HEAD changes do not silently alter
it. The new checkout contains committed content; uncommitted changes remain in
the source checkout. After creation, Tracr selects the checkout and starts a session there. With multiple session configurations, choose one before creating the worktree. If the session launch fails, **Retry session** launches it in the existing checkout.

Git 2.48 or newer with relative-worktree support is required for creation.
Relative links enable Git's `extensions.relativeWorktrees` repository extension;
older Git versions and incompatible Git tools cannot open that repository.
Ordinary browsing remains available without this creation capability.

The default container is ignored locally using `/.worktrees/` in the repository's
`info/exclude`, without editing tracked `.gitignore` files, making commits, or
changing global Git settings. Existing effective exclusions are reused. A custom
path inside another checkout of the same repository receives an exact subtree
exclusion. Outside paths need no exclusion and do not travel with the project.
Conflicting tracked ignore rules, tracked container content, and exclusion-write
failures stop creation and leave the inputs available for correction.

The main checkout must contain its ordinary `.git` directory. Bare repositories,
external Git directories, submodule checkouts, repositories containing submodules,
symlink destinations/parents, existing destinations, existing branch names, and
custom destinations inside unrelated repositories are not supported in this slice.
tracr does not force creation, reset branches, copy dirty files, or automatically
delete branches or directories after failure. Errors report observed partial state;
local exclusions or Git compatibility settings may remain after a failed attempt.

Moving the entire main checkout with its nested worktrees preserves the new Git
links. This does not update Codex session paths after a move outside tracr. Use
**Move folder** below to update supported descendant sessions along with the files,
or relink affected sessions after an external move. Existing absolute-linked
worktrees are not converted or repaired by creating a new one.

## Archive a Codex session

Select a row in **Sessions** and choose **Archive session** from Actions. Archiving preserves the conversation and hides it from
the default session list. Choose **Show archived sessions** from Actions. To resume an
archived conversation, unarchive it in Codex first.

If Codex still has the session open, the archive dialog explains how to clear
the blocker and **Retry**. It can close a listed Tracr terminal after
confirmation or offer to release an eligible idle Codex session.

## Delete a Codex session

Select a row in **Sessions** and press **Shift+Del**, or choose **Delete session…**
from `?`. Review the conversation and confirm **Delete session**. This
permanently deletes the selected Codex conversation and preserves its folder,
Git worktree, and other sessions. Choose **Show archived sessions** from Actions.

If the session is open, the dialog offers to close its Tracr terminal or
release an eligible idle Codex client. For other loaded sessions, close the
client and choose **Retry**. Tracr blocks deletion while the session has
attached side chats or spawned conversations.

## Discard a Git worktree and its conversations

Open a linked feature worktree’s workspace, then choose **Discard worktree…**
from Sessions Actions. The warning dialog previews local changes,
unmerged commits, and saved Codex conversations, including archived sessions
and side chats. Scroll to review the list, use Tab to focus the confirmation
field, and type the branch name. Then focus **Discard worktree** and press Enter.

Tracr verifies permanent deletion in Codex before removing the worktree. The
discard includes staged, modified, untracked, and ignored files and the local
feature branch. The dialog lists self-contained nested Git repositories whose
history will also be deleted. Submodules, linked checkouts, and repositories
using shared Git storage block discard.

Use **Close listed terminals…** and confirm to close the Tracr terminals shown
in the dialog. Tracr checks Codex readiness again after those terminals exit.
If a conversation stays loaded, close its client and choose **Retry**, or choose
**Release idle conversations** for eligible idle conversations. Review and
confirm the discard after the blockers clear.
If cleanup stops partway through, choose **Review unfinished discard** from Actions to review verified progress and
confirm the remaining cleanup.

## Move a folder and its sessions

Open the source folder’s workspace and choose **Move folder** from Sessions
Actions. Choose a destination using the directory browser.
End the path with `/` to preserve the original folder name: moving `project`
to `/archive/` produces `/archive/project`. Without a trailing slash, the path
is the exact new location, so `/archive/renamed` also renames the folder.
The previous folder and final path appear above the field. A compact Sessions
table beside the folder tree shows live states throughout the source subtree,
including archives. While this dialog is open, tracr automatically attempts to
release eligible detached idle sessions. Sessions still open in Codex stay
protected; closing them lets a later check release them. PageUp/PageDown scroll
the table. Narrow terminals stack
it below the tree. These hints do not replace the final safety checks. Press Enter to
preview, then Enter to confirm; Escape returns from the preview to editing.
The preview lists the affected sessions, including archived sessions and sessions
in subfolders. Enter confirms; Escape returns to editing, where Escape cancels.

The destination must not exist. This version supports directory renames within
one filesystem; it never merges directories, overwrites a destination, or falls
back to copying across disks. Hidden files and internal symlinks move with the
directory. Relative session paths are preserved, while unrelated sessions stay put.

Every configured Codex source is checked, independent of search and archive
visibility. Active sessions, unsupported permission settings, missing descendant
directories, or incomplete inventories block the move. Detached idle sessions are
released automatically while choosing a destination and checked again after
confirmation, before files move. Loaded archived
sessions and sessions with background terminals require manual closure; automatic
release is not yet verified for those cases. Codex storage and tracr's
recovery storage cannot be inside the folder being moved.

Progress is shown while files and session metadata are updated. These updates
are recoverable but are not an atomic transaction across Codex and the filesystem.
Folder failures use the same scrollable error dialog as session relinking.
Press **c** to copy the complete report, including both paths and all error
details; Enter or Esc closes it. If interrupted, **Move needs recovery** explains
the unfinished operation. Close the dialog and choose **Inspect/recover relocation** from Actions to inspect and finish it. Recovery checks directory identities and session
settings before continuing, and refuses conflicting external changes. It does
not automatically move files back. Folder journals live under tracr's state
directory in `folder-moves/`, alongside existing single-session journals.

Moving between filesystems and reconnecting a folder moved outside tracr are
future increments. Avoid changing the folder or opening affected sessions in
other applications while a move is in progress.


Large Git browser acceptance (separate from the normal verifier):

```sh
python3 scripts/git_acceptance.py target/release/tracr --output /tmp/tracr-git-acceptance.json
```

This generates disposable 30,000-commit and 64-branch repositories, checks
progressive loading, graph prefix continuity, old checkout HEADs and cancellation,
and records display/expansion latency, peak memory, command counts and settled
CPU. Timing values are measurements rather than CI speed thresholds. The normal
verifier includes real nested-repository, local-submodule, independent-clone and
bare-worktree ownership checks. Release smoke tests include Git lifecycle,
native notifications and deterministic idle checks.
