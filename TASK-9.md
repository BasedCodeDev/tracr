# Task 9 · Separate preview execution from its originating view

- Feature `switch-window-focus`
- Criteria AC-14
- Dependencies `[]`
- Status done

## Outcome

Extract the existing approved preview execution into an internally reusable process handle that the terminal host can own per session in task 5. Keep the current UI on the same execution path while this task lands independently. Carry launch-time checkout identity validation, process group cleanup and reaping, and bounded captured output into the handle. Provide a transferable recipe for a host RPC, an output/status snapshot, stop, and completion observation. Allow multiple controllers to read one execution over time without replacing the process. Keep approval and configuration editing in the existing view logic, and do not change swap or Attention routing in this task.

Q11 remains deferred.

## Shared edit areas

Checkout preview process worker and preview controller's local execution use. Task 5 integrates the terminal-host protocol and per-session review ownership.

## Acceptance checks

Existing preview controller tests and isolated synthetic checkout preview flow still pass. A focused execution test verifies that one child emits output read through successive observers and is stopped and reaped using the same execution handle.

## Progress and attempts

- Attempt 1 assigned to `based-task/switch-window-focus/task-9` at `/home/seb/Work/Based.Tracr/.worktrees/switch-window-focus-task-9`. Started at `1746998f498838b05df63e5ec8330b527134cb79`. Landed 532bd6f6f81331ae31061eb537e027bf4bbf20df after all 20 focused checkout-preview tests passed again on the rebased result.

- `checkout_preview::execution` exposes a serializable `ExecutionRecipe` with exact argv and byte-preserving checkout paths. The worker rechecks the root, marker, and Git directory device and inode before launch and while running. The existing controller still owns approval and configuration.
- `Execution::start` starts one worker independently of the host event loop. `snapshot` returns the execution status and a sanitized output tail of at most 64 KiB. `stop` requests process-group cleanup, `is_finished` checks completion synchronously, and `wait` observes the final status after the child is reaped. The existing local controller uses this same API.
- `env -u TRACR_DEV_CONTROL TMPDIR="$PWD/.tmp" CARGO_PROFILE_DEV_DEBUG=0 cargo test --locked --offline --target-dir .tmp/target checkout_preview --lib` passed 20 tests. The new tests cover successive observations and stopping of one child PID, a non-UTF-8 recipe round trip, rejection of a replaced checkout marker, and bounded safe output.
- `env -u TRACR_DEV_CONTROL TMPDIR="$PWD/.tmp" CARGO_PROFILE_DEV_DEBUG=0 cargo build --locked --offline --target-dir .tmp/target --bin tracr` passed. `env -u TRACR_DEV_CONTROL TMPDIR="$PWD/.tmp" PYTHONDONTWRITEBYTECODE=1 python tests/fixtures/app-server/checkout_preview_check.py .tmp/target/debug/tracr` passed with disposable Git checkouts, a synthetic Codex daemon, and an isolated terminal host.
- `rustfmt --check --edition 2024 --config skip_children=true src/checkout_preview.rs src/checkout_preview/execution.rs` and `git diff --check` passed. Repository-wide `cargo fmt --check` reported pre-existing differences in `dialogs.rs`, `commit_info.rs`, `error_dialog.rs`, and `relocation.rs`.
