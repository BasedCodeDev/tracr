# Task 1 — Introduce the session focus adapter

Feature: session-switch-platform
Criteria: AC-1, AC-2, AC-3
Dependencies: none
Status: in progress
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
