//! Debounced, bounded status reads kept independent of history refreshes.
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{sync::oneshot, task::JoinHandle};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub files: usize,
    pub staged: usize,
    pub modified: usize,
    pub untracked: usize,
}
impl Counts {
    pub fn dirty(&self) -> bool {
        self.staged + self.modified + self.untracked > 0
    }
    pub fn description(&self) -> String {
        if self.dirty() {
            format!(
                "{} staged, {} modified, {} untracked",
                self.staged, self.modified, self.untracked
            )
        } else {
            "Clean — no uncommitted changes".into()
        }
    }
}
pub type Status = Result<Counts, String>;
pub(crate) struct StatusRecord<'a> {
    pub index: u8,
    pub worktree: u8,
    pub path: &'a [u8],
    pub source: Option<&'a [u8]>,
}

pub(crate) fn visit_status<'a>(
    data: &'a [u8],
    mut visit: impl FnMut(StatusRecord<'a>) -> Result<(), String>,
) -> Result<(), String> {
    let mut records = data.split(|b| *b == 0).filter(|record| !record.is_empty());
    while let Some(record) = records.next() {
        if record.len() < 4 || record[2] != b' ' {
            return Err("Invalid Git status output".into());
        }
        let (index, worktree) = (record[0], record[1]);
        if (index, worktree) == (b'!', b'!') {
            continue;
        }
        let source = if matches!(index, b'R' | b'C') || matches!(worktree, b'R' | b'C') {
            Some(records.next().ok_or("Incomplete Git rename status")?)
        } else {
            None
        };
        visit(StatusRecord {
            index,
            worktree,
            path: &record[3..],
            source,
        })?;
    }
    Ok(())
}

fn parse(data: &[u8]) -> Status {
    let mut counts = Counts::default();
    let mut paths = BTreeSet::new();
    visit_status(data, |record| {
        paths.insert(record.path);
        if (record.index, record.worktree) == (b'?', b'?') {
            counts.untracked += 1;
        } else {
            counts.staged += usize::from(record.index != b' ');
            counts.modified += usize::from(record.worktree != b' ');
        }
        Ok(())
    })?;
    counts.files = paths.len();
    Ok(counts)
}

pub(crate) async fn read_porcelain(path: &Path) -> Result<Vec<u8>, String> {
    crate::git::read(
        path,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )
    .await
}

pub async fn read(path: &Path) -> Status {
    parse(&read_porcelain(path).await?)
}

#[derive(Default)]
struct WatchSet {
    watcher: Option<RecommendedWatcher>,
    paths: BTreeSet<PathBuf>,
}

impl WatchSet {
    fn reconcile(
        &mut self,
        desired: &BTreeSet<PathBuf>,
        events: Arc<Mutex<BTreeSet<PathBuf>>>,
    ) -> bool {
        if desired.is_empty() {
            *self = Self::default();
            return false;
        }
        if self.watcher.is_none() {
            self.watcher =
                notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    let mut pending = events.lock().unwrap();
                    match event {
                        Ok(event) if !matches!(event.kind, EventKind::Access(_)) => {
                            if event.need_rescan() {
                                pending.insert(PathBuf::new());
                            }
                            pending.extend(event.paths);
                            if pending.len() > 1024 {
                                pending.clear();
                                pending.insert(PathBuf::new());
                            }
                        }
                        Err(_) => {
                            pending.insert(PathBuf::new());
                        }
                        _ => {}
                    }
                })
                .ok();
        }
        let Some(watcher) = &mut self.watcher else {
            return false;
        };
        for path in self.paths.difference(desired) {
            let _ = watcher.unwatch(path);
        }
        self.paths.retain(|path| desired.contains(path));
        let mut added = false;
        for path in desired.difference(&self.paths).cloned().collect::<Vec<_>>() {
            if watcher.watch(&path, RecursiveMode::Recursive).is_ok() {
                self.paths.insert(path);
                added = true;
            }
        }
        added
    }
}

#[derive(Default)]
pub struct Monitor {
    watches: WatchSet,
    watch_update: Option<oneshot::Receiver<(WatchSet, bool)>>,
    watch_target: BTreeSet<PathBuf>,
    events: Arc<Mutex<BTreeSet<PathBuf>>>,
    roots: BTreeSet<PathBuf>,
    fallback: Option<Instant>,
    pending: BTreeMap<PathBuf, Instant>,
    tasks: BTreeMap<PathBuf, JoinHandle<(Status, Option<String>)>>,
    generation: Option<u64>,
}
impl Monitor {
    pub fn sync(&mut self, browser: &mut crate::browser::Browser) {
        let roots: BTreeSet<_> = browser
            .repositories
            .values()
            .flat_map(|r| &r.worktrees)
            .filter(|w| !w.bare)
            .map(|w| w.path.clone())
            .collect();
        let now = Instant::now();
        for root in self.roots.difference(&roots) {
            if let Some(task) = self.tasks.remove(root) {
                task.abort();
            }
            self.pending.remove(root);
        }
        for root in roots.difference(&self.roots) {
            self.pending.insert(root.clone(), now);
        }
        let desired: BTreeSet<_> = roots
            .iter()
            .cloned()
            .chain(browser.repositories.keys().cloned())
            .collect();
        if let Some(result) = self.watch_update.as_mut().map(oneshot::Receiver::try_recv) {
            match result {
                Ok((watches, added)) => {
                    self.watch_update = None;
                    self.watches = watches;
                    if added {
                        // A change between the first status read and subscription may have been missed.
                        self.pending
                            .extend(roots.iter().map(|root| (root.clone(), now)));
                    }
                }
                Err(oneshot::error::TryRecvError::Closed) => self.watch_update = None,
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
        }
        if self.watch_update.is_none() && self.watches.paths == desired {
            self.fallback = None;
        }
        let retry_due = self.fallback.is_some_and(|due| now >= due);
        if retry_due {
            for root in &roots {
                self.pending.entry(root.clone()).or_insert(now);
            }
            self.fallback = Some(now + Duration::from_secs(5));
        }
        if self.watch_update.is_none()
            && self.watches.paths != desired
            && (self.watch_target != desired || self.fallback.is_none() || retry_due)
        {
            self.watch_target = desired.clone();
            self.fallback.get_or_insert(now + Duration::from_secs(5));
            let mut watches = std::mem::take(&mut self.watches);
            let events = self.events.clone();
            let (tx, rx) = oneshot::channel();
            // notify waits for recursive directory registration to finish. Keep
            // that wait off both the UI and the async runtime's shutdown path.
            if std::thread::Builder::new()
                .name("tracr-worktree-watches".into())
                .spawn(move || {
                    let added = watches.reconcile(&desired, events);
                    let _ = tx.send((watches, added));
                })
                .is_ok()
            {
                self.watch_update = Some(rx);
            }
        }
        if self.generation != Some(browser.git_generation) {
            self.generation = Some(browser.git_generation);
            for root in &roots {
                self.pending.insert(root.clone(), now);
            }
        }
        self.roots = roots;
        browser
            .worktree_status
            .retain(|path, _| self.roots.contains(path));
        browser
            .worktree_status_revisions
            .retain(|path, _| self.roots.contains(path));
        browser
            .clean_worktree_heads
            .retain(|path, _| self.roots.contains(path));
    }
    pub async fn tick(&mut self, browser: &mut crate::browser::Browser) -> bool {
        let previous_count = browser.worktree_status.len();
        self.sync(browser);
        let now = Instant::now();
        let events = std::mem::take(&mut *self.events.lock().unwrap());
        for event in events {
            let metadata = browser
                .repositories
                .keys()
                .find(|common| event.starts_with(common));
            if let Some(common) = metadata {
                let relative = event.strip_prefix(common).unwrap();
                if relative
                    .components()
                    .any(|c| matches!(c.as_os_str().to_str(), Some("objects" | "logs")))
                    || event.extension().is_some_and(|e| e == "lock")
                {
                    continue;
                }
            }
            for root in &self.roots {
                let same_repo = metadata.is_some_and(|id| {
                    browser.repositories[id]
                        .worktrees
                        .iter()
                        .any(|w| &w.path == root)
                });
                if event.as_os_str().is_empty() || event.starts_with(root) || same_repo {
                    self.pending
                        .entry(root.clone())
                        .or_insert(now + Duration::from_millis(300));
                }
            }
        }
        let finished: Vec<_> = self
            .tasks
            .iter()
            .filter(|(_, t)| t.is_finished())
            .map(|(p, _)| p.clone())
            .collect();
        let mut changed = browser.worktree_status.len() != previous_count;
        for path in finished {
            let (result, clean_head) = self
                .tasks
                .remove(&path)
                .unwrap()
                .await
                .unwrap_or_else(|e| (Err(e.to_string()), None));
            if !self.pending.contains_key(&path) {
                if let Some(head) = clean_head {
                    browser.clean_worktree_heads.insert(path.clone(), head);
                } else if !result.as_ref().is_ok_and(|counts| !counts.dirty()) {
                    browser.clean_worktree_heads.remove(&path);
                }
                let revision = browser
                    .worktree_status_revisions
                    .entry(path.clone())
                    .or_default();
                *revision = revision.wrapping_add(1);
                if browser.worktree_status.get(&path) != Some(&result) {
                    browser.worktree_status.insert(path, result);
                    changed = true;
                }
            }
        }
        let due: Vec<_> = self
            .pending
            .iter()
            .filter(|(p, due)| **due <= now && !self.tasks.contains_key(*p))
            .take(4usize.saturating_sub(self.tasks.len()))
            .map(|(p, _)| p.clone())
            .collect();
        for path in due {
            self.pending.remove(&path);
            let target = path.clone();
            let was_dirty = browser
                .worktree_status
                .get(&path)
                .is_some_and(|status| status.as_ref().is_ok_and(Counts::dirty));
            self.tasks.insert(
                path,
                tokio::spawn(async move {
                    let status = read(&target).await;
                    // A clean transition may be a commit. Read HEAD here so a
                    // slower worktree inventory cannot select the previous commit.
                    let clean_head =
                        if was_dirty && status.as_ref().is_ok_and(|counts| !counts.dirty()) {
                            crate::git::head(&target)
                                .await
                                .ok()
                                .and_then(|head| head.oid)
                        } else {
                            None
                        };
                    (status, clean_head)
                }),
            );
        }
        changed
    }
    pub async fn shutdown(&mut self) {
        self.watch_update = None;
        self.watches = WatchSet::default();
        self.watch_target.clear();
        self.fallback = None;
        self.roots.clear();
        self.events.lock().unwrap().clear();
        self.pending.clear();
        for (_, task) in std::mem::take(&mut self.tasks) {
            task.abort();
            let _ = task.await;
        }
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        for task in self.tasks.values() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_counts_handle_renames_and_unusual_paths() {
        let counts = parse(
            b"M  staged\0 M unstaged\0MM both\0?? new\nfile\0R  new name\0old name\0!! ignored\0",
        )
        .unwrap();
        assert_eq!(
            counts,
            Counts {
                files: 5,
                staged: 3,
                modified: 2,
                untracked: 1
            }
        );
        assert!(counts.dirty());
        assert!(!parse(b"").unwrap().dirty());
        assert!(parse(b"R  missing source\0").is_err());
    }
    #[tokio::test]
    async fn real_changes_refresh_both_checkouts_and_ignore_ignored_files() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main");
        let linked = temp.path().join("linked");
        std::fs::create_dir(&main).unwrap();
        let git = |path: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(path)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&main, &["init", "-qb", "main"]);
        std::fs::write(main.join("tracked"), "initial").unwrap();
        std::fs::write(main.join(".gitignore"), "ignored\n").unwrap();
        git(&main, &["add", "."]);
        git(
            &main,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-qm",
                "initial",
            ],
        );
        git(
            &main,
            &[
                "worktree",
                "add",
                "-qb",
                "feature",
                linked.to_str().unwrap(),
            ],
        );
        let repository = crate::git::discover(&main).await.unwrap();
        let watch_target =
            BTreeSet::from([main.clone(), linked.clone(), repository.common_dir.clone()]);
        let mut browser = crate::browser::Browser::new(vec![]);
        browser
            .repositories
            .insert(repository.common_dir.clone(), repository);
        let mut monitor = Monitor::default();
        async fn expect(
            monitor: &mut Monitor,
            browser: &mut crate::browser::Browser,
            path: &Path,
            expected: Counts,
        ) {
            tokio::time::timeout(Duration::from_secs(8), async {
                loop {
                    monitor.tick(browser).await;
                    if browser.worktree_status.get(path) == Some(&Ok(expected.clone())) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
            })
            .await
            .expect("status did not refresh");
        }
        // Hold subscription completion across the first status read and edit.
        let (subscribed, registering) = oneshot::channel();
        monitor.watch_update = Some(registering);
        monitor.watch_target = watch_target.clone();
        expect(&mut monitor, &mut browser, &linked, Counts::default()).await;
        std::fs::write(linked.join("tracked"), "edited").unwrap();
        let mut watches = WatchSet::default();
        let added = watches.reconcile(&watch_target, monitor.events.clone());
        assert!(added);
        assert!(subscribed.send((watches, added)).is_ok());
        expect(
            &mut monitor,
            &mut browser,
            &linked,
            Counts {
                files: 1,
                modified: 1,
                ..Counts::default()
            },
        )
        .await;
        async fn expect_revision(
            monitor: &mut Monitor,
            browser: &mut crate::browser::Browser,
            path: &Path,
            previous: u64,
        ) {
            tokio::time::timeout(Duration::from_secs(8), async {
                while browser.worktree_status_revision(path) == previous {
                    monitor.tick(browser).await;
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
            })
            .await
            .expect("status revision did not advance");
        }
        let revision = browser.worktree_status_revision(&linked);
        assert_ne!(revision, 0);
        let previous_status = browser.worktree_status[&linked].clone();
        std::fs::write(linked.join("tracked"), "still modified").unwrap();
        expect_revision(&mut monitor, &mut browser, &linked, revision).await;
        assert_eq!(browser.worktree_status[&linked], previous_status);
        let revision = browser.worktree_status_revision(&linked);
        browser.git_generation += 1;
        expect_revision(&mut monitor, &mut browser, &linked, revision).await;
        assert_eq!(browser.worktree_status[&linked], previous_status);
        git(&linked, &["add", "tracked"]);
        expect(
            &mut monitor,
            &mut browser,
            &linked,
            Counts {
                files: 1,
                staged: 1,
                ..Counts::default()
            },
        )
        .await;
        std::fs::write(linked.join("tracked"), "edited again").unwrap();
        std::fs::create_dir(main.join("nested")).unwrap();
        for name in ["first", "second"] {
            std::fs::write(main.join("nested").join(name), "new").unwrap();
        }
        assert_eq!(read(&main).await.unwrap().files, 2);
        assert_eq!(
            read(&linked).await.unwrap(),
            Counts {
                files: 1,
                staged: 1,
                modified: 1,
                untracked: 0,
            }
        );
        git(&linked, &["rm", "--cached", "-f", "tracked"]);
        assert_eq!(
            read(&linked).await.unwrap(),
            Counts {
                files: 1,
                staged: 1,
                modified: 0,
                untracked: 1,
            }
        );
        for name in ["first", "second"] {
            std::fs::remove_file(main.join("nested").join(name)).unwrap();
        }
        git(&linked, &["reset", "--hard", "HEAD"]);
        expect(&mut monitor, &mut browser, &linked, Counts::default()).await;
        let before = crate::git::head(&linked).await.unwrap().oid.unwrap();
        assert_eq!(browser.clean_worktree_heads[&linked], before);
        std::fs::write(linked.join("tracked"), "to commit").unwrap();
        expect(
            &mut monitor,
            &mut browser,
            &linked,
            Counts {
                files: 1,
                modified: 1,
                ..Counts::default()
            },
        )
        .await;
        assert!(!browser.clean_worktree_heads.contains_key(&linked));
        git(
            &linked,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-aqm",
                "updated",
            ],
        );
        expect(&mut monitor, &mut browser, &linked, Counts::default()).await;
        let after = crate::git::head(&linked).await.unwrap().oid.unwrap();
        assert_ne!(before, after);
        assert_eq!(browser.clean_worktree_heads[&linked], after);
        std::fs::write(main.join("new\nfile"), "new").unwrap();
        expect(
            &mut monitor,
            &mut browser,
            &main,
            Counts {
                files: 1,
                untracked: 1,
                ..Counts::default()
            },
        )
        .await;
        std::fs::remove_file(main.join("new\nfile")).unwrap();
        std::fs::write(main.join("ignored"), "ignored").unwrap();
        expect(&mut monitor, &mut browser, &main, Counts::default()).await;
        assert_eq!(read(&main).await.unwrap(), Counts::default());
        monitor.shutdown().await;
    }
}
