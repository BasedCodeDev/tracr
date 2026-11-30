# Task 5 · Transfer active Attention reviews and preview processes

- Feature `switch-window-focus`
- Criteria AC-09, AC-12, AC-14
- Dependencies `[4, 9]`
- Status done

## Outcome

Transfer per-session active Attention review state and preview controls to the receiving view, including when both sessions are in review. Use task 9's execution handle in the shared host for running previews so a swap never restarts the process and existing output and controls remain available. Preserve existing preview safety and cleanup for normal stop, review exit, and stopped sessions.

Q11 remains deferred.

## Shared edit areas

Checkout preview and Attention controller, terminal host and swap notification application.

## Acceptance checks

Exercise review before preview, while preview is running, and both views reviewing. Verify unchanged process identity and output continuation, and stop the preview from the receiving view.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-5` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-5`. Verify the starting tip from the coordinator record. Checks and landing pending.

- Verified starting tip `ed4811aa789f3c08dfc01f5b9e0618345311a74a` on `based-task/switch-window-focus/task-5`. Integration target `switch-window-focus`.
- With `TRACR_DEV_CONTROL` unset and `TMPDIR` and `GIT_CEILING_DIRECTORIES` set to the task worktree's `.tmp`, `CARGO_PROFILE_DEV_DEBUG=0 cargo test --locked --offline --target-dir .tmp/b --lib --test browsing --test search -- --test-threads=4 --quiet` passed 360 library, 44 browsing and 3 search tests with 5 ignored.
- The two-view regression uses the terminal host command sockets and the TUI Open sessions picker and Actions menu. It transfers a pending confirmation and running review in opposite directions, preserves both turn IDs and the confirmation scroll, rejects preview control from the former owner even during shutdown, and renders further output after the original connection exits. The receiving view stops and reaps the original preview PID. The pending confirmation starts no process during the swap.
- `cargo build --locked --offline --target-dir .tmp/b --bin tracr` and the existing `tests/fixtures/app-server/checkout_preview_check.py .tmp/b/debug/tracr` passed. The interactive run used `PYTHONDONTWRITEBYTECODE=1`, a shortened temporary directory prefix for the Linux socket path limit, an isolated terminal host, and a synthetic Codex daemon. It exercised approval, explicit retry, settings changes, and preview process-group cleanup on owning-window exit.

- Rustfmt on changed Rust files and git diff --check passed. cargo clippy --locked --offline --target-dir .tmp/b --lib --no-deps passed with the existing Attention and Git list warnings.
- Landed 9ea4636923e5680b3a3f0df542b5d6ad1eefa4e3 after preserving both global Attention shortcuts and review transfer through the rebase. All 359 library, 44 browsing, 7 live-status, and 3 search tests passed again, with five ignored. Combined synthetic `checkout_preview_check.py`, `attention_legacy_check.py`, and `drawer_check.py` passed.

## Handoff

- Protocol version 5 carries `ReviewTransfer` with the exact terminal and conversation, focused turn ID, stage, notes and scroll. The existing swap moves that descriptor with the original terminal before either view is notified. `attention::restore_review` accepts it only for the outgoing session's newly assigned controller.
- `terminal_host::checkout_preview` owns the execution per hosted session. Launch, snapshot and stop use the matching terminal, conversation, swap epoch and controller token. The host inherits the initiating view's preview environment for that process. Configuration and approval stay in the TUI and a transferred confirmation still requires approval. Existing execution validation and process-group reaping apply through swap or owner exit.
- The existing Open sessions shortcut works while the Attention review is visible, so a user can invoke Swap Here with reviews active on both sides. The picker and existing workflow dialogs retain their input priority above the review.
