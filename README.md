# tracr

tracr is a Linux terminal application for browsing Codex sessions by folder,
searching metadata and conversation content, and resuming work in the same terminal. Browsing and
resume pass automated checks and isolated real-Codex acceptance with Codex 0.167.2.
Relink individual sessions or move a folder and its sessions together, with
recovery support verified on Codex 0.167.2 and 0.169.0.

## Install

On Linux x86_64 or ARM64:

```sh
curl -fsSL https://raw.githubusercontent.com/BasedCodeDev/tracr/main/install.sh | sh
```

The current preview is [v0.7.0](https://github.com/BasedCodeDev/tracr/releases/tag/v0.7.0).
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
macOS and Windows support are planned.

<details>
<summary>Custom installation, specific versions, and removal</summary>

```sh
curl -fsSL https://raw.githubusercontent.com/BasedCodeDev/tracr/main/install.sh | \
  TRACR_INSTALL_DIR="$HOME/bin" TRACR_VERSION=v0.7.0 sh
```

Installation directories must be absolute. License notices are saved in
`${XDG_DATA_HOME:-$HOME/.local/share}/tracr`. The installer leaves an existing
binary untouched if downloading, verification, or the version check fails.
It does not modify your shell configuration.

To uninstall the default installation, remove `~/.local/bin/tracr`. You may also
remove its license-notice directory above. Your Codex sessions are preserved.
Manual binaries and checksums are available from GitHub Releases.

</details>

### Install from source

With Rust and Cargo installed:

```sh
cargo install --git https://github.com/BasedCodeDev/tracr.git --locked
```

This installs to `~/.cargo/bin`; ensure that directory is on PATH. Developers can
also use `cargo install --path . --locked` from a checkout.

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
cargo run --locked -- browse --fixture tests/fixtures/sessions/catalog.json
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

`tracr` and `tracr browse` launch the terminal interface. Use
`tracr browse --fixture tests/fixtures/sessions/catalog.json` for synthetic data.
A terminal is required on stdin and stdout; use `tracr list` in pipelines.

Use `tracr .`, `tracr ~/Work/Seb.SysAdmin`, or `tracr browse PATH` to open
the Workspace menu with that directory selected for folder-scoped actions. Without a path,
Tracr restores the last visited folder. The first launch starts in the current
directory.

In Folders, choose **Create new session** from Actions. In the Search results
list, press **n** to start a session. Both work even when the folder already
contains sessions. The **New session** button in Search
uses the directory selected in Workspace. The **New session** dialog opens over
Workspace. Use **Choose folder…** to browse to or enter another existing
directory, including one that has never appeared in the tree. Cancel returns
you to your original directory. With one configuration, **Create session** is focused.
With several, select the configuration to use. Escape or Cancel returns to the
same Workspace tab. A launch error stays in the dialog so you can retry. On success,
the menu closes and the new session receives keyboard input. Creation requires
an existing folder and a source that supports launching sessions.

The last concrete folder is saved in `$XDG_STATE_HOME/tracr/browser-state.json`
(default `~/.local/state/tracr/browser-state.json`). Explicit paths override this
preference. Fixture browsing and `tracr list` never read or update it.

Relative paths use the caller's current directory. Missing directories can still
be browsed; existing files are rejected. Paths are matched lexically, without
resolving symlink aliases. Use `tracr ./list` for a folder named `list`, and
`tracr -- -folder` for a path beginning with a dash. Archives remain hidden until
you toggle them. The `list` command does not accept a folder argument.

The dev script builds inside the repository and launches from your caller directory,
so relative fixture and configuration arguments also resolve there.


Folders, Activity and Search use `⑂` for an open branch and `⑃` for a merged
branch. In Search, Codex conversations show the checkout branch before the
working path, for example `⑂ topic · /project/src`. The open-branch icon pulses purple, like the `↪` indicator for a
session controlled by another view. A dim red `⑃` marks the default branch. When branch status is
unavailable, Search shows any known branch name. When status is unavailable in Folders, linked checkouts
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
worktree rows continue updating. Manual graph navigation preserves your selected
commit until you press `f` to follow HEAD again.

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

The active Codex terminal fills the coding area. **Alt+backtick** or the **[Workspace]** button opens the Workspace menu above it. On a fresh launch with an empty background, the directory tree has focus above Search. Workspace stays visible until a session opens or you quit.

Press **F5** to launch the checkout preview. With the Workspace menu open, F5
uses the background session’s checkout. Closing the preview returns to the same
tab and row. **Shift+F5** edits the launcher command.

Click the working path or press **Alt+1** to expand the directory selector.
The tree sits above Search or Git and scrolls when it reaches half the available
height. Moving to a directory updates the panel underneath immediately.
With the filter clear, press **Escape** to fold the tree and return to that panel. Selecting a
content tab also folds the tree. The path at the top shows the selected checkout.

### Find a project in Folders

With Folders focused, type part of a project name or its local root folder name.
The first character replaces the tree with matching names and local paths.
Matching ignores case. For example, a project named `Atlas-API` checked out in
`~/work/backend` matches both `api` and `back`. Parent paths, branch names and
session titles do not contribute to a match.

The filter searches beyond the current zoomed folder and includes collapsed branches.
Each known local Git repository appears once, including repositories with no sessions
or remote. Its subdirectories and linked worktrees belong to that project. Separate
clones appear separately. Outside Git, each exact working directory recorded by an
AI session qualifies as a workspace. Parent and child directories need sessions
of their own. A workspace with only archived sessions appears when archives are shown.

Use Up and Down to highlight a result. Enter clears the filter and selects its root
in Folders, even if it has just one session. From there, choose a worktree or session.
Backspace edits the query. Deleting the last character or pressing Escape restores
the previous tree and selection. If “No matching projects” appears, Enter does nothing.

Letter keys such as **q**, **j** and **n** type into the filter while Folders has
focus. To run a command there, clear the filter and press **?** to open Actions,
then choose the command by name.

### Workspace shortcuts

Use the shifted shortcuts from a running session to open Workspace at a destination.
They also work inside Workspace.

| In Workspace | In a session or Workspace | Destination |
|---|---|---|
| Alt+1 | Alt+Shift+1 | Folders (directory selector) |
| Alt+2 | Alt+Shift+2 | Search |
| Alt+3 | Alt+Shift+3 | Git (when the selected folder is in a repository) |

Search and Git use equal, compact tabs. Git keeps the third shortcut. If Git is
visible while you move outside a repository, it shows an empty state. Click a tab or
press its shortcut to return to its last focused control and row. Search also
keeps its query. Terminals that report Alt press and release show numbers above
available tabs while Alt is held. Tab and Shift+Tab move forward and backward
through controls within the current tab. Use the arrow keys to select rows.
An open dialog handles its own keyboard input.

- In the unfiltered Folders tree, **Right Arrow** expands a collapsed folder with children and keeps
  it selected. Press Right again to focus Search. On a leaf or an aggregate
  row such as Unlinked folders, Right focuses Search immediately. In Git
  Worktrees, Right focuses Search, or commit details in expanded Git history.
- A plain **backtick** performs the **Escape** action in Workspace and its dialogs. It types a literal backtick in text fields and in the coding terminal. Escape dismisses a child dialog. With a terminal underneath, Escape or **Alt+backtick** closes Workspace and restores terminal input. Reopening Workspace restores the last tab and row.

- In the unfiltered Folders tree, Up and Down visit every visible folder and open
  session. Left selects the owning folder from a session. On a folder header,
  Left collapses it or selects its parent.
  Right from a session focuses its item in Search when available.
- On a folder header, Enter opens a sole running session or a sole saved
  session. With multiple choices, focus moves to Search. A new session can
  appear there while Codex is still saving it. Enter starts a new session
  automatically after discovery confirms the folder is empty. Choose **Create new session** from Actions
  to start another session.
- Workspace tab selections and scroll positions survive toggles and terminal resizes.
  Dialogs belong to the area that opened them: toggling preserves unfinished
  forms in both areas. Background operations continue and their results return
  to the originating area.
- Page Up / Page Down move by one visible page in lists, search results, and pickers.
  Home / End select the first / last item.
- A hollow **Working changes** node appears directly below each dirty checkout’s
  heading in the commit’s section.
  Select a node and press `Enter` or `i` to open the **Path**, **State**, and **Changes** table.
  **Tracked** and **Untracked** start expanded, with file counts and recursive change totals on directory rows.
  **Ignored** starts collapsed. Open a directory to list its ignored files by name and path. Reopen it or press Refresh (`r`) to update its listing. Refresh also detects edits to tracked files inside ignored directories. Ignored files show a dash for changes and do not contribute to the graph count.
  Click a section or directory, or select it and press Return to toggle it. Right expands it and Left collapses it. Each heading keeps its fold state during refresh.
  Green additions and red removals compare each file to HEAD. Staging labels are color-coded.
  Use Up and Down to select a file and see its full checkout-relative path below the tree. Renames show both paths there. In zoomed Git, select the
  node to show the same overview on the right.
  Press `Enter`, `i`, or `Tab` to focus that pane, then press `Enter` on a changed file or click it
  to see its diff. Use `←` or `→` to switch between a file’s patches. `Esc` returns from the diff to the file list. When a selected
  checkout becomes clean, the node disappears and selection moves to its HEAD.
- Git Worktrees anchors the default branch's first-parent history in the leftmost
  graph lane and colors that lane and its branch label cyan. Other graph lanes use
  the remaining colors. Detection prefers local `main`, then `master`, then
  `origin/HEAD`, then an unambiguous default from other remote HEAD refs; a matching
  local branch takes precedence over its remote-tracking ref. This uses local Git
  metadata without fetching. If no default is identifiable, the usual graph layout
  remains. Commit order and checkout HEAD following are unchanged.
- In Git history, Page Up / Page Down move by a page of commit and session rows.
  Home / End select the first / last loaded item. Approaching the end loads more
  history. Left or `h` scrolls left; `l` scrolls right. Manual movement stops HEAD
  following; `f` resumes it. Selecting another worktree or its checkout
  root follows HEAD automatically.
  The top-right `↑` border marker indicates rows above the preview; the
  bottom-right `↓` indicates rows below it or more history available to load.
- With Git focused, `z` opens Git history on the left and a compact commit
  information panel on the right when a commit is selected. Commit details follow the selection,
  including the related commit for branch labels and session rows, and keeps your
  chosen Overview, Files or Details tab as you browse. Each new commit
  starts at the top of that tab. While a new commit loads, the previous details
  remain visible until the replacement is ready.
  Tab or Shift+Tab switches focus between history and details. Press `i` to focus
  details and use its tabs, scrolling and copy shortcuts. Enter in the details
  pane or a click on `⧉` beside the hash copies the full hash. Escape, Backspace
  or `i` returns focus to history without leaving zoom. `z` restores the normal
  layout from either panel, as shown at the bottom-right of Commit Info.
  Alt+arrows navigate within the split. Dialogs close before panel focus changes.
  Outside zoom, `i` opens the commit-information modal.
- In Git history (WorkTrees), `i` opens information for the highlighted commit:
  full hash, parents, refs, author and committer dates, full message, and file
  change statistics. Overview, Files, and Details tabs separate the message,
  changed paths, and full metadata. Switch tabs with Left/Right or `1`/`2`/`3`;
  use Up/Down, `j`/`k`, or Page Up/Down to scroll. Use the `⧉` button beside
  the hash to copy the full hash and the `⧉` button in the footer to copy all
  details. Click either button or focus it with Tab and press Enter. The `y`
  and `c` shortcuts copy the hash and details respectively. Escape or `i` closes.
- Open sessions appear beneath their worktree's HEAD commit, including
  sessions in the main project folder and subfolders. Rows show the title and
  status, with worktree labels when several worktrees share a commit. Waiting
  sessions appear first, followed by errors, running, and idle sessions. Newer
  sessions come first within each status. Activity updates without reloading Git.
- Highlighting a Git session keeps the background terminal visible beneath the menu. Activate the row to switch sessions.

- Enter on a Git session row selects its folder and resumes the session,
  or offers relinking if its folder is missing. Enter on a commit selects its worktree folder,
  offering a chooser when multiple worktrees match, then applies the same
  zero/one/many-session behavior as Enter in Folders. Session rows appear as their
  HEAD commits become available in loaded history.
- Enter on a Search result resumes it or offers relinking when its folder is missing.
- `n` in Search: create a new session in the selected folder.
- In Folders, choose **Create worktree** from Actions to start from checkout HEAD.
  In expanded Git history, **w** starts from the selected commit when available.
- `m` in Search: move the selected session. Choose an existing destination,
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
- `/` focuses the search field in Search. Type to filter by title, ID, path,
  provider, or branch. Up and Down move into the results list. Enter or a
  double-click opens the selected result. Ctrl+U clears the query. An empty
  query shows recent sessions within the active scope and archive setting.
- `i` in Search: open session information; `c` copies it, and Enter/Esc/`i` closes it.
- Choose **Show archived sessions** or **Refresh sessions** from Actions. In
  the Search results list, **a** toggles archives and **r** refreshes.
- `?`: open the grouped action menu. Up/Down or `j/k` selects a command; Enter
  closes the menu and runs it. Unavailable commands show a reason and remain
  disabled. Esc or `?` closes without changing the browser. Page Up / Page Down move
  one page in the menu. Home / End select the first / last command.
- Ctrl+C quits while browsing. In the Search results list, **q** also quits.

Every search term must match. Folder search includes sessions recorded in
the selected folder and its subtree. Linked worktrees belong to their owning
project in this hierarchy, even when stored elsewhere on disk. Select the filesystem
root to search all sessions, including conversations with no recorded directory.
Moving between directories preserves your query.

**Deep search**

Press `/` to open search. The compact mode indicator shows **Deep search: OFF/ON**
and explains what is being searched. Press Tab once to select the toggle, then
Space to change it; `Ctrl+D` is also available as a shortcut. Deep search includes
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
**Approval** or **Input** is orange. Folders, Git, and the **Activity panel**
show the same status for each open session.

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

With an open session selected in Folders, Git, Search, or the **Activity panel**, press
**Del**, **x**, or **Shift+U**, or choose **Stop session** from Actions. This action
authorizes Tracr to interrupt its active turn, stop its background commands, and close its
Tracr-managed terminal as needed.

In Activity and Workspace, the current Stop step replaces the status to the left of
the session title. You can move to another session while the stop runs. Activity
briefly shows **Stopped** on that row after a successful stop. When the row disappears,
Activity keeps your selection or, if you were on that row, selects the session immediately
above it. Removing the first row selects the session below it. This also works when
Activity covers the session’s terminal.

Stopping a parent includes its idle child agents, even when the parent is already
unloaded. The parent row names the child being stopped, and each child shows its own
progress and outcome. If an idle child stays loaded, Stop continues with the other
verified idle children and reports how many stopped. Each release is attempted once.
If a child is running, waiting for input, or has background
commands, Tracr names the child and leaves the family open. Select that child directly
to authorize stopping its work. Saved conversations remain available after Stop.

If closing a terminal also requires closing other chats, Tracr lists those chats and
the work that would be interrupted. Choose **Stop both chats** or **Stop all N chats**
to approve the listed group, or cancel to keep them running. If the group or its work
changes, review the updated list before confirming. A chat in its own terminal can
be stopped independently. If Tracr cannot complete a stop, the affected row shows the reason.

Choose **Stop sessions…** from Actions on a folder header to review stopping the open
sessions in that folder and its displayed descendants. Saved conversations stay in folder
history and return to the open lists when reopened.

The footer reports when the shared daemon is unavailable and retries every five
seconds. Sessions with no verifiable runtime state may show **Status unknown**.
Approval waits and runtime errors require a report from Codex's daemon or a
terminal hosted by Tracr.
Metadata browsing and `tracr list` still work.

Missing directories appear under Unlinked folders. Permission errors remain
inaccessible rather than unlinked. Folder matching uses exact paths; select a child
folder to see its sessions. Archive visibility affects search.

Refresh retains old results while new pages load; failed sources remain visibly
incomplete. A successful refresh removes records no longer listed by that source.
Each Workspace tab has its own actions. The focused panel’s border shows **? Actions**
(or **?** when narrow), opening its actions and shortcuts. Current-tab actions come
first, including item navigation, with available actions above dimmed unavailable
ones. A divider separates these from **Global** actions such as switching panels,
Activity panel, Search, refresh, and quit. Type to filter by action name,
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
Alt+backtick or Ctrl+Space open the Workspace menu, including while coding:

```toml
[keybindings]
"drawer.toggle" = ["Alt+`", "Ctrl+Space"]
```

The first key is primary. An empty list unbinds the command. **Restore defaults**
removes its override and restores the shipped bindings.

Normal browsing reserves no shortcut footer rows. Feedback, diagnostics, and
focused-folder status use one row when needed. Press **Ctrl+B** to open Search.

In Folders, select a session and choose **Session information** from Actions.
In Git, Search, or the **Activity panel**, press **i** to view its information.
Use arrows, PageUp/PageDown, or Home/End to scroll, **c** to copy, and **i**, Enter,
or Escape to close. Closing information returns to the selected session.

Information is grouped into Session, Location, and Technical details, with aligned
labels and wrapped values. Narrow terminals stack labels above values. The title
and copy controls stay visible while scrolling, and copying keeps your position.
Missing metadata reads “Not recorded”; uncertain states read “Unknown”.

Browsing never opens Info automatically. If a fresh resume check discovers a
changed destination, tracr stops the launch and opens **Session folder changed**
with both paths. Close that warning and press Enter separately in Search to
request resume again; the destination is checked again before launch.

Details are fetched separately after that source finishes discovery. When Codex
lists one folder but reads another, Session information shows both without silently
regrouping the session. The Search pane shows how long ago each session was
last active, ordered from newest to oldest. Exact timestamps remain available
as local dates with a timezone in Session information, and as Unix seconds in CLI output.

Live discovery explicitly includes non-interactive and subagent source kinds
exposed by the tested Codex protocol, and pages active/archived inventories.
Internal Guardian approval-review sessions are excluded by their source metadata
from discovery, search, and folder counts. Ordinary sessions with the same title
and other subagents remain visible.
Backend-hidden attached threads are not separately traversed. Requests time out
after 20 seconds; quitting shuts down only app servers owned by tracr.
Press Enter in the Search pane to resume an active Codex session in
this terminal. tracr checks fresh metadata and the working directory before launch.
If the destination changed since it was displayed, review it and press Enter again.
Escape cancels preparation. Archived sessions and fixtures remain browse-only.

Codex receives the selected source's `CODEX_HOME` and an explicit working directory.
Enter opens the selected session from the list or the **Activity panel**.
**Ctrl+B** opens the Search tab. The background terminal keeps its dimensions and scroll position while browsing.

**Alt+F**, **Tab / Shift+Tab**, **Alt+arrow keys**, and **Alt+Enter** reach Codex
when coding owns input. Tracr dialogs retain their own Tab navigation.
In Folders, choose **Zoom into selected folder** from Actions to use it as the tree root, hiding ancestors
and unrelated branches. Its descendants and displayed worktrees remain navigable,
including worktrees outside that directory. The Folders title shows the focused
path. Choose **Zoom out of folder** from Actions to clear focus and keep the
current selection. Navigation outside the context through another panel clears
focus with a notice.

Focus is remembered separately for each launch folder (the explicit path, or the
current directory for plain `tracr`). A new explicit launch path starts focused
on that folder; a new plain-launch context restores the last visited folder with
the full tree. Clearing focus is remembered too.

Click a session, folder, or Git history row to focus its pane and select the item.
Double-click the same row to run its Enter action. Click ▸ or ▾ beside a folder
to expand or collapse it. Right-click a row to open its Actions menu, then click
a command. In Search, click a search result to select it and double-click to
open it. Double-click a picker row to activate it. Click a commit tab to switch between Overview, Files, and Details.

Click **[Workspace]** to open the menu. The coding terminal reserves one bottom row for Workspace and preview controls.

Click a dialog field to edit it, or press and release on a button to activate it.
Clicking outside a confirmation keeps it open. Scroll the list or report under the
pointer with the wheel. Click the scrollbar above or below its thumb to move one
page, or drag the thumb to a position. Scrolling preserves the selected row and
keyboard focus.

In expanded Git history, drag the divider to resize the graph and commit details. The terminal keeps its size underneath.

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
Codex. **Alt+backtick** toggles the Workspace menu, and keyboard input follows focus.

Press **Alt+Shift+backtick** in the terminal or Workspace to open the **Activity panel**.
Projects are ordered by their most recent sent user message. Subagents appear below their
parent, even across projects, and their input counts toward the parent’s project.
The Project and Worktree labels stay fixed while project names and their sessions scroll below. Linked
worktrees share the main checkout’s folder name. Each session shows its branch when
applicable and the age of its own last input at the far right. An em dash means the age is unknown.
Use the arrow keys or **j/k** to select a running session and **Enter** to open it.
Press **Alt+Shift+backtick** again, **Esc**, or a plain **backtick** to return to the
terminal or Workspace tab where you started.

Folders groups open sessions by location. Git shows them below each displayed
worktree’s HEAD. A new session joins these lists as soon as Tracr verifies its identity.

Folders, Search, and Git Worktrees group Codex subagents under their parent
conversation in the same checkout. Groups start expanded. Click the disclosure
or use **Expand subagents** and **Collapse subagents** in Actions to set the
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
Use Folders, Git, or **O** in a new Tracr window to return to them. Choosing
**Stop session** ends the selected session. Exiting Codex also
returns its folder to the session list. Open sessions last as long as their
background process runs.

Opening an empty folder simultaneously in two Tracr windows shares the first
session. Press **n** to deliberately start another session.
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

## Move a session from the CLI

Use the exact native ID from `tracr list --json` (`session.key.native_id`) and an
existing destination directory:

```sh
tracr move-session SESSION_ID /path/to/main-checkout --from /path/to/worktree
```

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
`live-relocations/`. Use the TUI's `u` action for exclusive-writer journal recovery.

Native acceptance (disposable homes, local scripted model, no credentials):

```sh
python3 -B scripts/check_codex_live_move.py --codex /absolute/path/to/codex --tracr target/debug/tracr
```

## Relink or relocate a session

Select the session and press `m`, or choose **Move session** from `?`. Supply an
existing directory using the folder tree or the editable **New folder** field
(absolute, `~/…`, or relative to tracr's launch directory).

- Up/Down selects a folder and fills the path field, including while typing.
- Enter in the picker tree expands or collapses the folder.
- Tab switches between the path field, tree, **Cancel**, and **Use this folder**.
- Type or paste a path to reveal it in the tree. Ctrl+U clears the field.
- Enter in the field focuses **Use this folder**; Enter on that button opens
  the preview. Esc cancels.

The tree starts at the closest existing parent of the original folder. It includes
hidden directories and loads expanded folders in the background.

Review the resolved destination and confirm. On success, tracr opens that folder
and highlights the same session. It does not start a model turn or launch a chat.

Relinking uses runtime API validation, with legacy and paginated histories. Codex
version numbers are diagnostic only; updates do not require compatibility approval.
Close the session in other Codex clients first, even if it is idle.
Native writer exclusion prevents changing a session owned elsewhere. Archived
sessions are temporarily unarchived and restored. The built-in `:workspace` and
`:read-only` profiles are supported, along with ordinary legacy read-only and trusted
single-root workspace-write settings. The confirmation shows the permission profile.
Custom profiles, full-access profiles, explicit extra writable roots, and multi-root
workspaces remain blocked. A permission-profile
rejection means tracr does not yet support moving that session with its current
permission settings; it does not mean you selected the wrong folder.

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
The original folder may still exist or be missing. Selecting the same directory,
including a symlink alias, is rejected. Use the separate **Move folder** action below to move files and descendant sessions together.

Private recovery journals live in `$XDG_STATE_HOME/tracr/relocations` (default
`~/.local/state/tracr/relocations`). If execution is interrupted, press `u` to inspect
and attempt guarded completion. Press `u` in recovery to cycle unfinished operations. Conflicting later changes are left untouched.
Escape cannot abandon a running mutation; forced termination leaves a journal.

See [relocation compatibility](docs/codex-relocation-compatibility.md) for the native
mechanism, supported permission profiles, and validation. Built-in profile checks cover
the production implementation and its real-Codex acceptance cases.

The session relink picker has **Folders** and **Worktrees** views. With the list
focused, Left selects Folders and Right selects Worktrees without wrapping;
within the path field those keys move the
caret. Worktrees lists all Git-registered checkouts for the session’s original
repository, including external locations. Up/Down or Enter fills the destination
with the selected worktree root; **Use this folder** still opens the preview,
and confirmation is required before relinking.

Each view remembers its own path. Returning to Folders restores the path and
tree position from before visiting Worktrees. Git discovery requires the original
session folder to exist in a repository; otherwise use Folders manually.
Missing worktrees are unavailable, and worktree selections are rechecked before
preview. This feature does not create, delete, or move Git worktrees.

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
completed Codex reply when available. Escape returns to the previous view
and leaves the preview running. F5 reopens it. Inside the preview, press
F5 or select **Stop preview** to stop its process group. Removing the checkout
or quitting Tracr also stops the preview.

After a normal exit, Tracr briefly shows **Preview complete** when you return
to the terminal. When the command fails, Tracr shows the end of its output with
**Retry** and **Edit command**.

## Create a Git worktree

In **Folders**, choose **Create worktree** from Actions to start from
that checkout's HEAD. In expanded **Git history**, use **w** or **Create worktree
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

Select a row in **Search** and press **Shift+A**, or choose **Archive
session** from `?`. Archiving preserves the conversation and hides it from
the default session list. Press **a** to show archived sessions. To resume an
archived conversation, unarchive it in Codex first.

If Codex still has the session open, the archive dialog explains how to clear
the blocker and **Retry**. It can close a listed Tracr terminal after
confirmation or offer to release an eligible idle Codex session.

## Delete a Codex session

Select a row in **Search** and press **Shift+Del**, or choose **Delete session…**
from `?`. Review the conversation and confirm **Delete session**. This
permanently deletes the selected Codex conversation and preserves its folder,
Git worktree, and other sessions. Use **a** to show archived sessions.

If the session is open, the dialog offers to close its Tracr terminal or
release an eligible idle Codex client. For other loaded sessions, close the
client and choose **Retry**. Tracr blocks deletion while the session has
attached side chats or spawned conversations.

## Discard a Git worktree and its conversations

Select a linked feature worktree header in **Folders** and press **Del**, or choose
**Discard worktree…** from `?`. The warning dialog previews local changes,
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

Select an existing folder in the **Folders** pane and choose **Move folder** from Actions. Choose a destination folder using the same directory browser as relinking.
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
