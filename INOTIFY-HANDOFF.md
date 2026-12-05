# Investigate Tracr’s inotify watch usage

Determine why multiple Tracr processes each registered tens of thousands of Linux file watches, then reduce watch usage while preserving Git and worktree auto-refresh. This investigation starts from local main at `f3c720c`.

## Incident and reproduction

On December 6, 2026, the per-user watch limit was 524,288. Five running Tracr processes each held approximately 56,700–58,100 watch entries. A direct call to `inotify_add_watch` for one directory returned `ENOSPC`. The following test also failed in isolation with “OS file watch limit reached” at `src/git_watch.rs:399`.

```sh
env -u TRACR_DEV_CONTROL cargo test --offline --locked --lib git_watch::tests::atomic_replacement_and_new_metadata_directories_remain_watched -- --exact
```

The incident blocked closeout of `current-window-session-icon` at `a683aff`. The icon passed its three acceptance criteria. The integrated run passed 32 of 46 stages. Five Git watcher tests and one worktree-status refresh test failed. Other fixtures, including resume and relink, also failed; their causes are unresolved. The prior runner inherited a development reload request, so clear `TRACR_DEV_CONTROL` when launching fixtures.

## Where to investigate

Start with `WatchSet::reconcile` in `src/worktree_status.rs`. It recursively registers desired roots and removes roots that drop out of the desired set. Trace the roots supplied to it as the user navigates. Compare this with the Git metadata registrations in `src/git_watch.rs`. Possible multipliers include nested linked worktrees, ignored build trees, and several windows independently watching overlapping roots. The measurements above identify the consuming processes but do not establish which subsystem or paths account for the watches.

## Measure and verify

1. Use a disposable repository with a linked worktree and a large ignored directory tree. Record the tree size, watch limit, Tracr PIDs and a baseline. On Linux, count watch entries per process with `grep -sh '^inotify wd:' /proc/<pid>/fdinfo/* | wc -l`, substituting the PID. Count entries rather than inotify file descriptors.
2. Repeat with one Tracr window, a second on the same repository, after switching projects, and after closing each test window. Record counts before and after the fix under the same workload. Show which registrations caused growth and when unused subscriptions are released.
3. Verify that tracked edits, new untracked files, and external Git ref changes refresh the UI in the main and linked checkout. Exercise ignored-directory churn and confirm idle CPU, Git commands, and redraws stay quiet. Use the existing git_watch, worktree_status, and idle fixtures.
4. Rerun the isolated regression above and `env -u TRACR_DEV_CONTROL ./scripts/check.sh --offline` under the existing watch limit. Report any remaining fixture failures separately so the icon session can retry closeout with accurate evidence.
