//! Native subscriptions for every listed checkout. All filesystem walks,
//! Git ignore queries and registration calls run on the registration thread.
use notify::{
    Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher,
    event::{CreateKind, RemoveKind},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub(super) type Targets = BTreeMap<PathBuf, PathBuf>; // checkout -> common directory
pub(super) type Events = BTreeMap<PathBuf, bool>; // path -> directory hint (also for deletions)
pub(super) type Mailbox = Arc<Mutex<Events>>;

fn enqueue(events: &mut Events, event: notify::Result<Event>) {
    let Ok(event) = event else {
        events.insert(PathBuf::new(), false);
        return;
    };
    if event.need_rescan() {
        events.insert(PathBuf::new(), false);
    }
    if matches!(event.kind, EventKind::Access(_)) || events.contains_key(Path::new("")) {
        return;
    }
    let folder = matches!(
        event.kind,
        EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder)
    );
    for path in event.paths {
        events
            .entry(path)
            .and_modify(|dir| *dir |= folder)
            .or_insert(folder);
    }
    if events.len() > 1024 {
        events.clear();
        events.insert(PathBuf::new(), false);
    }
}

#[derive(Default)]
struct Coverage {
    paths: BTreeSet<PathBuf>,
    modules: Targets,
    incomplete: bool,
}

#[derive(Default)]
pub(super) struct WatchSet {
    watcher: Option<RecommendedWatcher>,
    paths: BTreeSet<PathBuf>,
    // Keep successful checkout walks across retries and local directory changes.
    coverage: BTreeMap<PathBuf, Coverage>,
    failed: BTreeSet<PathBuf>,
    // A submodule uses its own ignore rules and contributes to its parent status.
    parents: BTreeMap<PathBuf, PathBuf>,
    repositories: Targets,
}

impl WatchSet {
    fn install(
        &mut self,
        path: &Path,
        mode: RecursiveMode,
        wanted: &mut BTreeSet<PathBuf>,
    ) -> io::Result<()> {
        wanted.insert(path.to_owned());
        // A replaced directory may have the same name and a new inode.
        self.watcher
            .as_mut()
            .unwrap()
            .watch(path, mode)
            .map_err(io::Error::other)?;
        self.paths.insert(path.to_owned());
        Ok(())
    }

    async fn checkout(
        &mut self,
        root: &Path,
        targets: &Targets,
        wanted: &mut BTreeSet<PathBuf>,
    ) -> io::Result<Vec<PathBuf>> {
        let mut modules = Vec::new();
        let mut level = vec![root.to_owned()];
        while !level.is_empty() {
            let mut children = Vec::new();
            for dir in level {
                // Install before enumerating children to close the discovery race.
                self.install(&dir, RecursiveMode::NonRecursive, wanted)?;
                for entry in dir.read_dir()? {
                    let entry = entry?;
                    if entry.file_type()?.is_dir() && entry.file_name() != ".git" {
                        let path = entry.path();
                        if !targets.values().any(|common| common == &path) {
                            children.push(path.strip_prefix(root).unwrap().to_owned());
                        }
                    }
                }
            }
            let excluded = crate::git::ignored_paths(root, &children, true)
                .await
                .map_err(io::Error::other)?;
            level = Vec::new();
            for relative in children.into_iter().filter(|p| !excluded.contains(p)) {
                let path = root.join(&relative);
                if path.join(".git").exists() {
                    let args: &[&OsStr] = &[
                        "--literal-pathspecs".as_ref(),
                        "ls-files".as_ref(),
                        "--stage".as_ref(),
                        "--".as_ref(),
                        relative.as_os_str(),
                    ];
                    let index = crate::git::read_diff(root, args, false)
                        .await
                        .map_err(io::Error::other)?;
                    if index.starts_with(b"160000 ") {
                        modules.push(path);
                    }
                } else if !targets.contains_key(&path) {
                    level.push(path);
                }
            }
        }
        Ok(modules)
    }

    async fn reconcile(
        &mut self,
        targets: &Targets,
        mailbox: Mailbox,
        refresh: &BTreeSet<PathBuf>,
    ) -> bool {
        if targets.is_empty() {
            *self = Self::default();
            return true;
        }
        if self.watcher.is_none() {
            self.watcher = notify::recommended_watcher(move |event| {
                enqueue(&mut mailbox.lock().unwrap(), event)
            })
            .ok();
        }
        if self.watcher.is_none() {
            return false;
        }
        let mut wanted = BTreeSet::new();
        self.parents.clear();
        self.failed.clear();
        self.repositories = targets.clone();
        let mut scopes: Vec<_> = targets.keys().cloned().collect();
        while let Some(scope) = scopes.pop() {
            if refresh.contains(&scope) || !self.coverage.contains_key(&scope) {
                let mut coverage = Coverage::default();
                match self.checkout(&scope, targets, &mut coverage.paths).await {
                    Ok(modules) => {
                        for module in modules {
                            let common = if let Some(common) = targets.get(&module) {
                                common.clone()
                            } else if let Ok(directory) =
                                crate::git::resolve_directory(&module).await
                            {
                                directory.common_dir
                            } else {
                                coverage.incomplete = true;
                                continue;
                            };
                            coverage.modules.insert(module, common);
                        }
                    }
                    Err(_) => coverage.incomplete = true,
                }
                self.coverage.insert(scope.clone(), coverage);
            }
            let coverage = &self.coverage[&scope];
            wanted.extend(coverage.paths.iter().cloned());
            if coverage.incomplete {
                self.failed.insert(scope.clone());
            }
            for (module, common) in &coverage.modules {
                self.parents.insert(module.clone(), scope.clone());
                if self
                    .repositories
                    .insert(module.clone(), common.clone())
                    .is_none()
                {
                    scopes.push(module.clone());
                }
            }
        }
        self.coverage
            .retain(|root, _| self.repositories.contains_key(root));
        let commons: BTreeSet<_> = self.repositories.values().cloned().collect();
        for common in commons {
            let result = (|| -> io::Result<()> {
                // Repeat discovery after adding metadata parents. Children born
                // before their parent was registered appear on the second pass.
                loop {
                    let before = wanted.len();
                    for (path, mode) in crate::git_watch::subscriptions(&common)? {
                        if !path.starts_with(common.join("logs")) {
                            self.install(&path, mode, &mut wanted)?;
                        }
                    }
                    if wanted.len() == before {
                        break;
                    }
                }
                Ok(())
            })();
            if result.is_err() {
                self.failed.extend(
                    self.repositories
                        .iter()
                        .filter(|(_, id)| **id == common)
                        .map(|(root, _)| root.clone()),
                );
            }
        }
        self.paths.retain(|path| {
            if wanted.contains(path) {
                return true;
            }
            let _ = self.watcher.as_mut().unwrap().unwatch(path);
            false
        });
        self.failed.is_empty()
    }

    pub(super) async fn update(
        &mut self,
        targets: &Targets,
        events: Events,
        mut rebuild: bool,
        retry: bool,
        mailbox: Mailbox,
    ) -> (BTreeSet<PathBuf>, bool) {
        let mut dirty = BTreeSet::new();
        let mut refresh = BTreeSet::new();
        if retry {
            refresh.extend(self.failed.iter().cloned());
            dirty.extend(self.failed.iter().cloned());
        }
        let mut candidates: BTreeMap<&PathBuf, Vec<PathBuf>> = BTreeMap::new();
        for (path, directory) in events {
            if path.as_os_str().is_empty() {
                rebuild = true;
                continue;
            }
            if let Some(common) = self
                .repositories
                .values()
                .filter(|common| path.starts_with(common))
                .max_by_key(|p| p.components().count())
            {
                let relative = path.strip_prefix(common).unwrap();
                let admin_path = if let Ok(registration) = relative.strip_prefix("worktrees") {
                    registration.components().skip(1).collect::<PathBuf>()
                } else {
                    relative.to_owned()
                };
                let change = crate::git_watch::path_change(common, &path);
                if change.is_some()
                    || admin_path == Path::new("index")
                    || admin_path == Path::new("info/exclude")
                {
                    dirty.extend(
                        self.repositories
                            .iter()
                            .filter(|(_, id)| *id == common)
                            .map(|(root, _)| root.clone()),
                    );
                    if change == Some(crate::git_watch::Change::Topology)
                        || directory
                        || path.is_dir()
                        || matches!(
                            admin_path.to_str(),
                            Some("info/exclude" | "config" | "config.worktree")
                        )
                    {
                        refresh.extend(
                            self.repositories
                                .iter()
                                .filter(|(_, id)| *id == common)
                                .map(|(root, _)| root.clone()),
                        );
                    }
                }
                continue;
            }
            let Some(root) = self
                .repositories
                .keys()
                .filter(|p| path.starts_with(p))
                .max_by_key(|p| p.components().count())
            else {
                continue;
            };
            if &path == root || path.file_name() == Some(OsStr::new(".gitignore")) {
                dirty.insert(root.clone());
                refresh.insert(root.clone());
                continue;
            }
            let relative = path.strip_prefix(root).unwrap().to_owned();
            if relative.starts_with(".git") {
                continue;
            }
            if directory || path.is_dir() || self.paths.contains(&path) {
                let directory_path = relative.join("");
                match crate::git::ignored_paths(root, std::slice::from_ref(&directory_path), true)
                    .await
                {
                    Ok(ignored) if ignored.contains(&directory_path) => {}
                    _ => {
                        dirty.insert(root.clone());
                        refresh.insert(root.clone());
                    }
                }
            } else {
                candidates.entry(root).or_default().push(relative);
            }
        }
        for (root, paths) in candidates {
            if crate::git::ignored_paths(root, &paths, false)
                .await
                .map_or(true, |excluded| paths.iter().any(|p| !excluded.contains(p)))
            {
                dirty.insert(root.clone());
            }
        }
        if rebuild || self.watcher.is_none() {
            dirty.extend(targets.keys().cloned());
            self.coverage.clear();
            refresh.extend(targets.keys().cloned());
        }
        // Replacing a checkout may replace all nested submodule inodes too.
        for module in self.parents.keys() {
            if self
                .parents
                .get(module)
                .is_some_and(|p| refresh.contains(p))
            {
                refresh.insert(module.clone());
            }
        }
        for path in dirty.clone() {
            let mut scope = &path;
            while let Some(parent) = self.parents.get(scope) {
                dirty.insert(parent.clone());
                scope = parent;
            }
        }
        let complete = if rebuild || retry || !refresh.is_empty() {
            self.reconcile(targets, mailbox, &refresh).await
        } else {
            self.failed.is_empty()
        };
        (dirty, complete)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git(root: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=Tester",
                "-c",
                "user.email=t@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn ignore_rules_nested_checkouts_metadata_and_release() {
        let fixture = tempfile::tempdir().unwrap();
        let main = fixture.path().join("project");
        fs::create_dir(&main).unwrap();
        git(&main, &["init", "-qb", "main"]);
        let rules = main.join(".gitignore");
        fs::write(&rules, b"build/\n:ignored/\ncheckouts/\n*.ignored\n").unwrap();
        git(&main, &["add", ".gitignore"]);
        git(&main, &["commit", "-qm", "initial"]);
        let linked = main.join("checkouts/linked");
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
        for dir in ["build/deep/output", ":ignored/sub", "src/:visible"] {
            fs::create_dir_all(main.join(dir)).unwrap();
        }
        let common = main.join(".git");
        let targets = Targets::from([
            (main.clone(), common.clone()),
            (linked.clone(), common.clone()),
        ]);
        let mailbox = Mailbox::default();
        let mut watches = WatchSet::default();
        assert!(
            watches
                .reconcile(&targets, mailbox.clone(), &BTreeSet::new())
                .await
        );
        assert!(watches.paths.contains(&main.join("src/:visible")));
        assert!(watches.paths.contains(&linked));
        assert!(!watches.paths.contains(&main.join("checkouts")));
        assert!(
            !watches
                .paths
                .iter()
                .any(|path| path.starts_with(main.join("build"))
                    || path.starts_with(main.join(":ignored"))
                    || path.starts_with(common.join("objects"))
                    || path.starts_with(common.join("logs")))
        );
        mailbox.lock().unwrap().clear();
        fs::write(main.join("build/deep/output/file"), b"ignored").unwrap();
        fs::create_dir(main.join("build/next")).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            mailbox.lock().unwrap().is_empty(),
            "ignored churn reached the worker"
        );
        let events = Events::from([(main.join(":file.ignored"), false)]);
        let (dirty, _) = watches
            .update(&targets, events, false, false, mailbox.clone())
            .await;
        assert!(dirty.is_empty());

        let events = Events::from([(linked.join("tracked"), false)]);
        let (dirty, _) = watches
            .update(&targets, events, false, false, mailbox.clone())
            .await;
        assert_eq!(dirty, BTreeSet::from([linked.clone()]));

        fs::write(&rules, b"checkouts/\n").unwrap();
        let events = Events::from([(rules, false)]);
        let (dirty, complete) = watches
            .update(&targets, events, false, false, mailbox.clone())
            .await;
        assert!(complete);
        assert_eq!(dirty, BTreeSet::from([main.clone()]));
        assert!(watches.paths.contains(&main.join("build/deep/output")));
        let exclude = common.join("info/exclude");
        fs::write(&exclude, b"build/\n").unwrap();
        let (dirty, complete) = watches
            .update(
                &targets,
                Events::from([(exclude, false)]),
                false,
                false,
                mailbox.clone(),
            )
            .await;
        assert!(complete && dirty.contains(&main));
        assert!(!watches.paths.contains(&main.join("build")));
        let (dirty, _) = watches
            .update(
                &targets,
                Events::from([(common.join("refs/heads/main"), false)]),
                false,
                false,
                mailbox.clone(),
            )
            .await;
        assert_eq!(dirty, BTreeSet::from([main.clone(), linked.clone()]));

        let targets = Targets::from([(main.clone(), common)]);
        assert!(
            watches
                .reconcile(&targets, mailbox.clone(), &BTreeSet::new())
                .await
        );
        assert!(!watches.paths.contains(&linked));
        assert!(
            watches
                .reconcile(&Targets::new(), mailbox, &BTreeSet::new())
                .await
        );
        assert!(watches.paths.is_empty() && watches.watcher.is_none());
    }

    #[tokio::test]
    async fn retry_only_walks_and_dirties_incomplete_checkouts() {
        let fixture = tempfile::tempdir().unwrap();
        let healthy = fixture.path().join("healthy");
        let missing = fixture.path().join("missing");
        fs::create_dir(&healthy).unwrap();
        git(&healthy, &["init", "-qb", "main"]);
        let targets = Targets::from([
            (healthy.clone(), healthy.join(".git")),
            (missing.clone(), missing.join(".git")),
        ]);
        let mailbox = Mailbox::default();
        let mut watches = WatchSet::default();
        let (_, complete) = watches
            .update(&targets, Events::new(), true, false, mailbox.clone())
            .await;
        assert!(!complete);

        // Hold back the new directory event. An unnecessary walk would register it.
        let nested = healthy.join("nested");
        fs::create_dir(&nested).unwrap();
        let (dirty, complete) = watches
            .update(&targets, Events::new(), false, true, mailbox.clone())
            .await;
        assert!(!complete);
        assert_eq!(dirty, BTreeSet::from([missing.clone()]));
        assert!(!watches.paths.contains(&nested));

        let (dirty, complete) = watches
            .update(
                &targets,
                Events::from([(nested.clone(), true)]),
                false,
                false,
                mailbox.clone(),
            )
            .await;
        assert!(!complete);
        assert_eq!(dirty, BTreeSet::from([healthy]));
        assert!(watches.paths.contains(&nested));

        fs::create_dir(&missing).unwrap();
        git(&missing, &["init", "-qb", "main"]);
        let (dirty, complete) = watches
            .update(&targets, Events::new(), false, true, mailbox)
            .await;
        assert!(complete);
        assert_eq!(dirty, BTreeSet::from([missing.clone()]));
        assert!(watches.paths.contains(&missing));
        assert!(watches.paths.contains(&nested));
    }

    #[tokio::test]
    async fn submodule_edits_refresh_the_containing_checkout() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        git(root, &["init", "-qb", "main"]);
        let module = root.join("module");
        fs::create_dir_all(module.join("src")).unwrap();
        git(&module, &["init", "-qb", "main"]);
        fs::write(module.join("src/tracked"), b"initial").unwrap();
        git(&module, &["add", "."]);
        git(&module, &["commit", "-qm", "initial"]);
        git(root, &["add", "module"]);
        let targets = Targets::from([(root.to_owned(), root.join(".git"))]);
        let mut watches = WatchSet::default();
        let mailbox = Mailbox::default();
        assert!(
            watches
                .reconcile(&targets, mailbox.clone(), &BTreeSet::new())
                .await
        );
        assert!(watches.paths.contains(&module.join("src")));
        let (dirty, _) = watches
            .update(
                &targets,
                Events::from([(module.join("src/tracked"), false)]),
                false,
                false,
                mailbox,
            )
            .await;
        assert!(dirty.contains(root));
    }
}
