# Operation progress in Tracr

Status: awaiting design approval. Both interview rounds accepted in full.

Feature branch: `operation-progress`. Local merge target: `main`. Base: `35b0f31`. Feature worktree: `.worktrees/operation-progress`.

## User problem and design reference

A user waiting for Tracr needs to know that their action was received, what Tracr is doing, and when the result is available. The user liked the animated worktree creation dialog in the `processing-feedback-demo` example at `2604fc9` and requested a plan covering all relevant locations. Its timed transitions are demonstration data. Production transitions must correspond to observed operation state.

## Coverage

Apply the same behavior to keyboard, mouse, alternate panes, retry and recovery entry points that invoke the same operation. Coverage follows the user-visible wait, independent of the backend used.

### Source inventory

| Surface | Waits and available signals |
|---|---|
| Worktree operations | Creation review, add and verification (`src/worktree_create.rs` and `src/worktree_create_ui.rs`). Discard checks, session release, archive, deletion and recovery use task state and a journal with verified counts (`src/worktree_discard_ui.rs`, `src/worktree_discard.rs`). |
| Session and folder actions | Folder moves report phases and per-session counts (`src/folder_move.rs`). Session relocation exposes release and ownership acquisition (`src/relocation.rs`). Session release reports review counts, interrupt, background command stop and shutdown wait (`src/session_release_ui.rs`). Resume preparation and terminal recovery have visible pending states (`src/tui.rs`, `src/terminal_recovery.rs`). |
| Discovery and navigation | Browser source refresh, initial session list, path/worktree pickers and worktree discovery. Git navigation and history paging, commit details, working changes, diffs and session previews have distinct pending states. Inspect cached versus first-load paths (`src/browser.rs`, `src/git_history.rs`, `src/commit_info.rs`, `src/tui/working_changes.rs`, `src/session_preview.rs`, `src/tui.rs`). |
| Search and checkout preview | Deep search exposes checked, total and unavailable counts (`src/search.rs`). Checkout preview has startup/shutdown, review loading and command copy/save waits (`src/checkout_preview.rs` and its submodules). |

Shared transcript discovery also awaits repository validation, inventory and catalog construction before the picker opens (`src/tui.rs`, shared transcript picker). This is a concrete case where changing a label alone cannot make the progress indicator animate.

### Coverage and end conditions

| User action or wait | Where progress appears and when it ends |
|---|---|
| Create a worktree | Creation dialog keeps branch and destination visible. Review and validation finish at confirmation. After confirmation show checks, Git creation and verification, then the existing result or launch handoff. |
| Discard a worktree, archive associated sessions, or recover a partial discard | Review and execution dialog. Show applicable checks, release, archive, deletion and Git cleanup using backend or journal evidence. End at the next review, receipt or actionable error. |
| Move a folder, move or relink a session, fork into a checkout | Move/relink dialog or destination picker. Show destination validation, preparation and applicable execution phases. Show real per-session counts for batch work. End at review, completion, recovery or failure. |
| Inspect, interrupt, stop or release sessions and background commands | Session review/release dialog. Report review counts and relevant phases through stop confirmation. End at review, result or error. |
| Discover sessions, folders, worktrees or projects, validate a project choice | Affected list, picker or project dialog. Acknowledge explicit reloads even with cached content. Hand off to populated, empty or unavailable state. |
| Navigate Git history or load more, open commit details, working changes, diffs or a session preview | Affected pane or dialog. Identify the current selection or page being loaded. End at matching content, empty state or error. |
| Deep search | Search results area. Preserve checked/total and unavailable counts. End at results, no matches, cancellation or reported failure. |
| Open shared transcripts, select a transcript worktree, prepare a new session, draft, fork or resume, or recover a terminal | Picker, initiating view or recovery dialog. Indicate Tracr-owned lookup and preparation until choices, review, host handoff or error. |
| Start/stop a checkout preview, load its review, copy or save settings/commands, or copy terminal/dialog content | Existing preview, dialog or action status. Identify the pending request until ready, stopped, copied, saved or failed. A running preview or attached terminal is a result, not a continuing loading state. |

## Accepted decisions

Round 1 accepted in full by “y”. Q1 scopes the rollout to the interactive app. Q2 shows automatic loading when the visible result depends on it. Q3 reserves these indicators for Tracr operations and retains session status cues for agent activity. Q4 uses a checklist for distinct real stages and one labeled spinner for a simple wait. Q5 acknowledges user input immediately and delays animation by approximately 250 ms to avoid flicker.

Round 2 accepted in full by “y”. Q6 displays real completed/total units. Q7 displays elapsed time since the multi-stage operation started. Q8 keeps completed stages and marks failures alongside recovery. Q9 uses each workflow’s existing completion behavior immediately. Q10 places overlapping operations in their respective views. Q11 includes waits that currently block drawing. Q12 preserves cancellation boundaries and applicable controls.

## Implementation design

Use shared Ratatui rendering for a labeled spinner and a stage list. Drive state from the operation lifecycle, including stage events from workers where the UI currently receives only a final result. Count completed units with their actual denominator. A timer controls only spinner frames and elapsed seconds. Drive redraws from visible activity using the existing event loop. Clear or replace the indicator when the operation settles. Match asynchronous results to the active request so rapid navigation, retries and cancellation cannot revive obsolete state.

For waits that block drawing, move the slow lookup or preparation out of the input handler, acknowledge the request on the next frame and apply its result through the UI loop. Preserve confirmation, locking, cancellation, journals and error handling. In smaller panes prioritize the active action and actionable outcome. Keep stage meaning legible in plain text as well as color.

## Acceptance criteria

- AC1. During worktree creation the branch and destination stay visible and the active stage is identifiable as the operation advances from checks through creation to verification.
- AC2. Before implementation, the agreed inventory maps each distinct user-visible wait to a surface, progress signal and end condition, including shared behavior for equivalent entry points.

- AC3. Interactive Tracr operations are covered. An agent turn keeps its existing session status cues, and a child terminal owns its own output. Shell command output is outside this rollout.
- AC4. Opening an uncached preview shows its pending state. A periodic refresh of still-usable content stays quiet.
- AC5. The first available frame acknowledges a user action. A quick completion produces no spinner flash. A continuing wait animates after approximately 250 ms.
- AC6. A simple wait has one labeled indicator. A multi-stage workflow advances its checklist from real stage events.
- AC7. Known totals show completed/total units; unknown totals use the operation label. The elapsed seconds in multi-stage dialogs span the entire run.
- AC8. A failed stage stops animating, retains earlier completed stages, and exposes the existing reason and recovery affordance. Success immediately yields the existing result or receipt.
- AC9. Overlapping operations render in their own visible surfaces. Navigating away, retrying or cancelling prevents stale completion from replacing the current selection. No global task footer is introduced.
- AC10. While a slow shared transcript lookup or comparable preparation runs, the interface draws progress and responds to permitted input. Existing cancellation boundaries remain visible and effective.
- AC11. Verify representative fast and slow simple waits, multi-stage success and partial failure, known-count search, overlaps and stale responses. Exercise the equivalent entry points in the coverage map, plus a narrow terminal, a cached refresh and an already-running child terminal.

## Approval

All interview questions Q1–Q12 are settled. Complete design confirmation is pending before task breakdown.
