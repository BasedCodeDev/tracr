# Focus an open Tracr session

- Feature branch `switch-window-focus`
- Local merge target `main`
- Status: feature verified
- Held question ID: Q11

## User problem

Opening a running session from another Tracr window currently creates another view of the same terminal and transfers input and terminal sizing to the new view. The user wants to continue in the existing terminal at its current location, including on another Hyprland workspace or monitor, with a deliberate choice to move the session or watch it locally.

The current Attention router activates its target inside the Tracr instance that invokes it. Replace that routing behavior with a shared **Next attention** action that can take the user to the existing session window or pane across desktop locations.

## Agreed behavior and scope

- Apply one navigation policy to session activation throughout Tracr, including Folders, Sessions, Git Worktrees, search, and the Open sessions picker. Mouse and keyboard activation have the same result. Automatic opening of a folder's sole session uses the same policy. F5 and Attention preview stay local.
- A jump goes to the live Tracr view that is displaying the requested session and owns its input. When the requesting view already displays and controls the session, keep it there. When the former controller has switched away or disappeared, open the session locally. An active session that can be opened locally uses its existing hosted terminal.
- Default activation jumps immediately when an eligible controlling view is elsewhere. The session's Actions menu lists **Move to**, **Swap Here** when applicable, and **Spectate here** last.
- **Swap Here** exchanges the contents of two Tracr views. Each view displays and controls the session the other view held. When the requesting view has no active session, it receives the running session and the previous view returns to its session list. A session still active behind the requesting view's picker or Actions menu qualifies. Both Tracr instances stay open and their windows or panes stay in place. Attention review and Tracr dialogs do not block swapping.
- An active Attention review follows its session to the receiving view. The receiving view resumes the same review step without requiring F5 and takes over the controls and output of any preview already running. If both sessions have active reviews, each review follows its own session.
- A pending Tracr **Stop session** confirmation follows the session it targets. The swap itself leaves the session running. Choosing **Stop** in the receiving view uses the normal stop workflow against the same session.
- **Spectate here** stays read-only and permits watching, scrolling, and copying. Taking input control requires an explicit action. Enter in the spectator view leaves input ownership where it is.
- Successful jumps use the ordinary focused appearance. The session receives input immediately when its terminal has input focus within Tracr. A Tracr dialog or Attention review already open over the destination session stays open and handles subsequent input as usual. The initiating Enter or mouse action is consumed by the source. Preserve the source list, selection, and scroll position, and close the Actions menu if it triggered the jump.
- If an offered jump fails, **View here** opens read-only while another view still displays and controls the session. If that view has switched away or closed, open the session locally with input control.
- Only Tracr-managed sessions qualify for a jump. External sessions may still appear in Tracr's inventory. Show jump actions only where Tracr can identify an eligible destination.
- Hyprland on Omarchy is the first desktop integration. Support separate terminal windows on the same workspace, across ordinary workspaces and monitors, and in fullscreen. Terminal-emulator tabs and Omarchy scratchpads are outside the initial scope. Prefer a window association that works across terminal emulators.
- Deliver Hyprland window focus first, then Herdr TUI navigation across workspaces, tabs, and panes in one local attached client. Multiple attached clients, named-server navigation, remote machines, Windows, and other desktop platforms are outside those milestones.
- **Next attention** selects the next session needing attention across eligible Tracr views and uses the same navigation request as **Move to**. It goes to the existing controlling view, including across Hyprland workspaces and monitors. Route selection is shared across Tracr instances. The per-session Attention review, live preview, and swap behavior remain part of the feature.
- Use the existing **Alt+~** binding and **Next attention** Actions entry from any Tracr view, including during Attention review. The shortcut is scoped to Tracr. A desktop-wide shortcut that runs from other apps is outside the agreed scope.
- Include eligible sessions in ordinary folders and Git worktrees. Next attention visits only reachable views currently displaying and controlling a Tracr-managed session. Running sessions with no such view remain available to open explicitly. If there is nowhere to jump, stay in the current view and show a brief message.
- Rank approval and input requests ahead of completed turns, oldest waiting first within each group. Share the visit cycle across views so repeated requests visit other eligible sessions before returning to a previously visited item.
- A new approval or input request is a fresh attention item even when its session was already visited in the current cycle. It is eligible on the next explicit request at its ordinary priority.
- **Next attention** and **Done & next** are explicit navigation actions. Submitting a response, confirming that the agent started working, and a new item becoming ready leave focus in the current view. A jump shows the destination's current terminal or review. F5 is the explicit way to start a new review or preview.
- **Done & next** acknowledges the current completed turn across Tracr views before selecting the next destination. Changing the view that controls the session keeps the acknowledgement. A later completed turn or new input request can make the session eligible again.

## Architectural direction

Register each Tracr instance's environment with a central registry. The existing per-user terminal host is the proposed registry because it already arbitrates input ownership and deduplicates launches. Track the session actually displayed by each registered view independently of the last attachment or the remembered folder view. Revalidate the displayed session, controller, and destination when acting, including when another instance wins the launch race.

Bind transferred Attention review state to the hosted session. Tracr currently keeps the focused Attention item in the TUI view and manages preview processes in that view's checkout preview controller. Give the running preview a lifetime independent of the outgoing view so the receiving view can take over the same process across Tracr instances. Preserve the review step, preview output and controls, and the session identity and normal validation of the pending stop action.

Expose a common navigation request to Tracr UI callers. Keep compositor, terminal, and multiplexer discovery and activation behind environment-specific adapters. The Herdr adapter can resolve a pane while the desktop adapter activates its enclosing window. A discovery or activation result must distinguish a missing or stale target from a platform failure so the UI can open locally or offer **View here** as appropriate.

Replace the per-view Attention target activation and automatic advance paths with shared selection and navigation using the terminal host's live view registry. Keep review and preview ownership tied to the session. Track visits by session and attention item, and review acknowledgements by session and completed turn, so both survive changes in controller or view. Revalidate the current attention item and its destination before attempting focus. A stale or failed target can be skipped in favor of another eligible view. Attention navigation does not attach locally as a fallback. Route any explicit review advance through the same path.

Hyprland supports exact window selectors. A live spike must prove how Tracr associates a registered view with the right window independently of its displayed session title. Hyprland 0.56.2 chooses dispatch syntax based on the active Lua or legacy configuration parser. [Hyprland dispatcher implementation](https://github.com/hyprwm/Hyprland/blob/v0.56.2/src/debug/HyprCtl.cpp#L1043-L1070)

Herdr 0.9.5 supports exact pane focus over its socket. Source review shows that it switches workspace and tab, selects the pane for input, and updates all attached shell clients on that server. The public request has no per-client selector, and the public snapshot provides no outer-window identity. The title API targets Herdr's foreground client. A live spike must verify visible focus in a single client and how Tracr identifies the enclosing window. The earlier shell could not reach the live compositor and was outside Herdr. [Pane focus](https://github.com/herdrdev/herdr/blob/v0.9.5/src/app/api/panes.rs#L476-L491) · [Client view updates](https://github.com/herdrdev/herdr/blob/v0.9.5/src/server/headless/client_views.rs#L765-L853) · [Snapshot schema](https://github.com/herdrdev/herdr/blob/v0.9.5/src/api/schema/session.rs#L6-L22)

## Acceptance criteria

| ID | Observable result |
| --- | --- |
| AC-01 | Activating the same session from each supported list or search entry point follows the same navigation policy with mouse and keyboard. Automatic opening of a folder's sole session uses that policy. F5 and Attention previews stay local. |
| AC-02 | When another view displays and controls a session, **Move to** focuses it without attaching the requesting view. Normal focus appearance is sufficient and input reaches the session immediately when its terminal has input focus. An existing Tracr dialog or Attention review stays open. The source consumes the initiating key or mouse action. |
| AC-03 | Opening a session already displayed and controlled locally keeps it local. If the previous controller shows a different session or has closed, opening the still-running session locally reuses its terminal. |
| AC-04 | Default activation jumps immediately for an eligible session elsewhere. The Actions menu lists **Move to**, **Swap Here** when applicable, and **Spectate here** last. Spectators can scroll and copy. Pressing Enter leaves input ownership with the controller. |
| AC-05 | A failed direct session jump offers **View here**, which opens read-only while the other view still displays and controls the session. If the other view switched away or closed, the session opens locally with input control. An externally launched session does not offer a Tracr jump. |
| AC-06 | On Hyprland, the intended terminal receives keyboard focus on the same workspace, across ordinary workspaces and monitors, and in a fullscreen case. A similarly titled terminal is never selected by mistake. |
| AC-07 | All session entry points use a shared navigation request. Platform discovery and focus calls stay behind the adapters. A target that switches sessions or closes after being selected never receives a stale jump. |
| AC-08 | **Swap Here** from an empty view transfers the still-running session with scrollback and pending agent approvals intact. The former display returns to its session list. |
| AC-09 | Swapping a local session A with a remote session B leaves the local view displaying and controlling B and the remote view displaying and controlling A. Both running terminals retain their scrollback and pending agent approvals. A local session behind the picker qualifies. An open Attention review or Tracr dialog does not block the swap. A stale swap request cannot move just one session. |
| AC-10 | After a successful jump, the source retains its list, selection, and scroll position. The Actions menu used to jump is closed. |
| AC-11 | In one local Herdr TUI client, the target workspace, tab, and pane become visible and ready for input. When the client is hosted in a different Hyprland window, that window receives focus as well. |
| AC-12 | After **Swap Here**, an Attention review is visible at the same review step in the view that received its session. The user can continue reviewing there without pressing F5. If both sessions have reviews open, each follows its own session. |
| AC-13 | After a swap with a **Stop session** confirmation open, the session is still running and the confirmation appears in the receiving view. Choosing **Stop** there follows Tracr's normal stop checks and applies to the same session. In a two-session swap, the other session remains running. |
| AC-14 | If an Attention preview is running during a swap, the receiving view displays its existing state and output and can control the same preview process. The preview continues without a restart or a second process. |
| AC-15 | Invoking **Next attention** in Tracr A can focus the existing controlling view of a session in Tracr B on a different supported Hyprland workspace or monitor. The session stays in B and A does not attach to it. Invoking the action again from B uses the same shared attention routing. The Herdr milestone exercises the same behavior across panes. |
| AC-16 | **Alt+~** and **Next attention** can route from a Tracr browser, terminal, or Attention review. Approval and input requests rank ahead of completed turns, oldest first within each group. Reachable controlling views in both ordinary folders and Git worktrees qualify. |
| AC-17 | With three eligible views, repeated requests across the destination views visit the other eligible sessions before revisiting one. A session with no controlling view is skipped. If there is no eligible destination, the current view stays focused and reports that there is nowhere to jump. |
| AC-18 | Replying to a session and receiving new attention activity cause no automatic jump. Explicit **Done & next** can jump. Landing on a completed turn with no review open does not start a preview, and landing on an existing review leaves it visible. |
| AC-19 | After a session is visited, a new approval or input request for it enters the current cycle as a new item. On the next explicit request it ranks ahead of an unvisited completed turn. |
| AC-20 | After **Done & next**, the same completed turn is skipped from any Tracr view, including after **Swap Here**. A later completed turn or a new input request makes the session eligible again. |

## Held decision

- Q11 · Whether Swap Here and Spectate here remain available when Tracr knows the controlling view but the platform cannot activate it. Held at the user's request.

## Integrated verification

Reviewed source tip `1fd21b36f96ea88dab8e66900fea650828491025` against local `main` at
`f3264e600362e06c25cf1e11a96338434514c583`. Q11 remains held.

| Criteria | Evidence |
| --- | --- |
| AC-01–05, AC-07, AC-10 | The keyboard, mouse, browsing, search, and host tests cover activation routes, exact displayed ownership, local reuse, retained picker state, spectating, and View here. The shortened Codex title fixture exercises a legacy resolved session key. Snapshot tests reject a different locally running conversation. The live Foot spectator retained the original input controller after Enter and received subsequent PTY output. |
| AC-06 and AC-11 | In Hyprland 0.56.2 and Foot, default activation focused the registered session window on the same workspace, in fullscreen on an ordinary second workspace, and on the second monitor. The next Wayland key reached the existing session. An adapter spike distinguished windows with identical titles and the same Foot server PID. In Herdr 0.9.5, default activation and Next attention reached the exact hidden workspace, tab, and split pane and focused its outer Hyprland window. |
| AC-08–09, AC-12–14 | The multiprocess terminal-host tests exercised one- and two-session swaps, different pending dialogs and review steps, input and scrollback, stale and conflicting swaps, and a Stop action that affects only its original PTY. A running preview retained its PID, output and controls after the outgoing window exited. The live Foot fixture transferred a running session and its pending Stop dialog into an empty view, then continued input to the same session. |
| AC-15–20 | A live Alt+~ request reached the waiting session across Hyprland workspaces and in Herdr. Three-view host tests covered priority, age, shared visits, fresh requests, acknowledgement of the exact turn across a swap, and an unreachable or failed destination. UI and synthetic PTY tests covered explicit Done & next, no jump on reply or activity, no automatic preview on arrival, and F5 for local review. |

Format, offline build, strict all-target Clippy, 513 Rust tests, and 61
Python tests passed on the integrated feature. Ten Rust tests were ignored
by the existing suite. The targeted search, mouse, focus, terminal, drawer,
checkout-preview, and Attention PTY checks passed. The registration fix
also passed a live probe with 420 ms of simulated compositor query failures
and 150 ms of temporarily hidden title matches, which left the previous
build unregistered.

The repository-wide `scripts/check.sh --offline` comparison passed 34 of 42
stages on the integrated tree immediately before the final adapter-only
registration fix. Eight PTY failures reproduced at the same assertions on
the original local target with the same short scratch setup. They were Git
lifecycle, Git sessions, inline resize, terminal sharing's later picker
title, session release, worktree creation, worktree overlay, and worktree
discard. The final fix was verified with strict checks, both complete unit
suites, the targeted PTY checks, and the live compositor checks. The
feature met its acceptance criteria.

The first baseline run exposed long socket path constraints in a nested
worktree. The integrated comparison used a short, canonical repository-local
temporary directory and a clean test environment. Desktop probes waited for
host registration before sending input. Disposable windows, session hosts,
and the Herdr server were cleaned up after each run.
