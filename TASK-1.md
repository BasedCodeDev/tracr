# Task 1 — Introduce the session focus adapter

Feature: session-switch-platform
Criteria: AC-1, AC-2, AC-3, AC-4, AC-5
Dependencies: none
Status: done
Branch: based-task/session-switch-platform/task-1
Worktree: /home/seb/Work/Based.Tracr/.worktrees/session-switch-platform-task-1

Connect the normal manual and Attention switch paths to a shared platform-neutral adapter. Keep registration payloads opaque to the TUI and preserve existing Linux and terminal-host behavior, including revalidation immediately before dispatch. Demonstrate a second implementation without a live compositor.

Run focused tests for session focus, session navigation, and Attention. Record the runs and results here.

## Approved scope and verification

- Criteria AC-1 through AC-5. Preserve the existing status record and use the linked checkout identified above for the first dispatch. Neither that branch nor its checkout existed at reconciliation.
- Shared edit areas include the platform module, UI navigation, terminal-host routing and tests, and maintainer documentation.
- Move adapter selection, registration handling, and activation behind the focus interface. Preserve the serialized Linux registrations and current switch, fallback, and ownership policy. Document adding another adapter in the same change so that the guide matches the implemented interface.
- Exercise manual switching and Next attention with a second adapter, covering successful activation, rejection after host revalidation, and activation failure. Verify current behavior through Linux adapter tests and host/TUI integration tests.
- Record the starting tip, post-rebase results, and landed commit in the progress below.

## Progress

- Attempt 1 assigned to the branch and checkout above. No prior attempt resources or implementation were present.

- Started from `dea192bd2ccbc8864b01764a76e1c57b5813cbaf`. Adapter selection and registration parsing now live behind the shared focus interface. The host and UI use an opaque registration and preserve the distinction between Actions envelope recognition and Attention payload validation.
- With `TRACR_DEV_CONTROL` unset and isolated `TMPDIR` and `GIT_CEILING_DIRECTORIES`, `cargo test --locked --offline --lib --target-dir .tmp/target` passed 365 tests with 4 ignored. The test sandbox initially prevented Unix socket creation. The confined run with socket and PTY access passed. The alternate adapter exercised real manual and Next attention routing for success, host staleness between selection and activation, and platform failure. The Linux fixture verified the exact Herdr and Hyprland payload, outer encoding, version recognition, and startup and activation behaviors.
- `cargo clippy --locked --offline --all-targets --target-dir .tmp/target -- -D warnings`, `cargo build --locked --offline --bin tracr --target-dir .tmp/target`, `cargo fmt --check`, and `git diff --check` passed. The maintainer guide covers adding another adapter and running the relevant shared checks.

- Landed `67d9cb9cf4cf5d8e5f202bbd45792c9a0b473db2` after rebase verification on `dea192b`. The coordinator reran nine focus adapter tests, thirteen navigation tests, twenty-two Attention tests, formatting and strict Clippy. The rebased source also passed real manual activation and Next attention between disposable Foot windows on different Hyprland workspaces, including subsequent keystroke delivery to the controlling session. Herdr coverage used the adapter composition and identity fixtures.
