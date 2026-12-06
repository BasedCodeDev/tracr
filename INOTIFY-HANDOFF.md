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

## Implementation and measurements

The worktree-status monitor recursively watched every listed checkout and each Git common directory. Its subscriptions extended into ignored output and Git objects. On one existing Tracr process, a single descriptor held 57,960 watch entries. Matching directory inodes within Based.Tracr alone identified 8,114 under scratch directories, 4,223 under build targets and 1,774 under Git directories. The controlled fixture below isolates the ignored-directory contribution.

The updated status monitor registers eligible checkout directories individually and uses targeted Git metadata subscriptions. Ignored directories are skipped even if they contain a tracked file. Explicit Git Refresh discovers such edits. Opening an ignored directory in Working changes reads its contents on demand.

Run `scripts/measure_inotify.py <binary> --directories 2048 --output <result.json>` with Python 3 on Linux. The fixture adds 2,048 directories to each of two ignored build trees, counts entries in each process’s fdinfo and samples Git commands, terminal output and CPU for three seconds.

| Stage | Before, entries per window | After, entries per window |
|---|---:|---:|
| One window, empty build trees | 58 | 30 |
| Add 4,096 ignored directories | 4,154 | 30 |
| Open second window | 4,154 / 4,154 | 30 / 30 |
| Switch project in first window | 4,151 / 4,154 | 27 / 30 |
| Close second window | 4,151 / 0 | 27 / 0 |
| Remove linked checkout | 2,096 / 0 | 22 / 0 |
| Close first window | 0 / 0 | 0 / 0 |

The baseline was local main at `5c14a6e`, PIDs 3532030 and 3552547. Updated PIDs were 2845133 and 2867836. The baseline held 2,049 watches per ignored build tree and eight inside the primary object store. The updated binary held zero in all three locations. Both binaries detected an edit in the inactive project's linked checkout after the second window exited.

During ignored churn the baseline ran three Git status probes and used 1.65% parent CPU and 0.00% child CPU. The updated binary recorded zero Git commands and zero CPU ticks. Neither emitted terminal output. At idle both recorded zero Git commands and output, with 0.33% parent CPU in each short sample.

The initial isolated test reproduced ENOSPC under the incident limit of 524,288. The host limit changed externally to 1,048,576 before the successful paired runs. Both columns were measured under that same higher limit.

## Verification after the fix

The isolated atomic metadata replacement regression passed. With `TRACR_DEV_CONTROL` unset, `./scripts/check.sh --offline` passed 43 of 47 stages on the integrated branch, including Rust tests, Clippy, idle and worktree status. Two watcher-related fixture assertions were then corrected and both fixtures passed individually. The Git watcher fixture permits the edit-time ignore query and still requires zero subsequent idle reads. The Working changes fixture waits for the asynchronously loaded branch label before inspecting its row.

Two remaining failures reproduced against an unmodified build of local main at `5c14a6e`. The resume fixture timed out waiting for the launch after a folder change. The relink fixture timed out waiting for “Session relinked and verified.” Track these separately when retrying the icon closeout.
