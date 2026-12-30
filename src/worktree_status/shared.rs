//! One native subscription set and status queue per matching inventory.
//! Repository geometry and interactive operations remain local to the view.
use super::*;
use crate::{
    browser::Browser,
    shared::{Channel, Role},
};

#[derive(serde::Serialize, serde::Deserialize)]
struct Entry {
    root: PathBuf,
    revision: u64,
    status: Status,
    clean_head: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Snapshot {
    owner: u64,
    entries: Vec<Entry>,
}

#[derive(Default)]
pub(crate) struct SharedMonitor {
    targets: Targets,
    channel: Channel,
    local: Option<Monitor>,
    remote: BTreeMap<PathBuf, (u64, u64)>,
    owner: u64,
    generation: Option<u64>,
    next: Option<Instant>,
    heartbeat: Option<Instant>,
}

impl SharedMonitor {
    pub(crate) async fn shutdown(&mut self) {
        if let Some(mut monitor) = self.local.take() {
            monitor.shutdown().await;
        }
        self.channel = Channel::default();
    }

    fn receive(&mut self, browser: &mut Browser, snapshot: Snapshot) -> bool {
        let mut changed = false;
        for entry in snapshot.entries {
            let path = entry.root;
            if !self.targets.contains_key(&path) {
                continue;
            }
            let stamp = (snapshot.owner, entry.revision);
            if self.remote.insert(path.clone(), stamp) == Some(stamp) {
                continue;
            }
            let revision = browser
                .worktree_status_revisions
                .entry(path.clone())
                .or_default();
            *revision = revision.wrapping_add(1);
            if let Some(head) = entry.clean_head {
                browser.clean_worktree_heads.insert(path.clone(), head);
            } else {
                browser.clean_worktree_heads.remove(&path);
            }
            if browser.worktree_status.get(&path) != Some(&entry.status) {
                browser.worktree_status.insert(path, entry.status);
                changed = true;
            }
        }
        changed
    }

    pub(crate) async fn tick(&mut self, browser: &mut Browser) -> bool {
        let now = Instant::now();
        let explicit = self
            .generation
            .replace(browser.git_generation)
            .is_some_and(|g| g != browser.git_generation);
        let mut changed = false;
        if explicit || self.next.is_none_or(|next| now >= next) {
            self.next = Some(now + Duration::from_millis(200));
            let desired = targets(browser);
            if self.targets != desired {
                self.channel = if desired.is_empty() {
                    Channel::default()
                } else {
                    Channel::new("status", &desired)
                };
                self.targets = desired;
                self.remote.clear();
                self.heartbeat = None;
                let count = browser.worktree_status.len();
                browser
                    .worktree_status
                    .retain(|p, _| self.targets.contains_key(p));
                browser
                    .worktree_status_revisions
                    .retain(|p, _| self.targets.contains_key(p));
                browser
                    .clean_worktree_heads
                    .retain(|p, _| self.targets.contains_key(p));
                changed = browser.worktree_status.len() != count;
            }
            if self.targets.is_empty() {
                self.local = None;
                return changed;
            }
            match self.channel.poll::<Snapshot>(Duration::from_secs(5)) {
                Role::Snapshot(snapshot) => {
                    self.local = None;
                    if explicit {
                        self.channel.request_refresh();
                    }
                    return self.receive(browser, snapshot) || changed;
                }
                Role::Waiting => {
                    self.local = None;
                    if explicit {
                        self.channel.request_refresh();
                    }
                    return changed;
                }
                Role::Owner | Role::Local => {
                    if self.local.is_none() {
                        self.local = Some(Monitor::default());
                        self.owner = crate::inline_terminal::monotonic_ns().unwrap_or_default();
                        self.remote.clear();
                        self.heartbeat = None;
                    }
                    if self.channel.take_refresh() {
                        self.local.as_mut().unwrap().generation = None;
                    }
                }
            }
        }
        let Some(local) = &mut self.local else {
            return changed;
        };
        let finished = local.tasks.values().any(|task| task.is_finished());
        changed |= local.tick_for(browser, &self.targets).await;
        if self.channel.owner()
            && (finished || changed || self.heartbeat.is_none_or(|at| now >= at))
        {
            let entries = browser
                .worktree_status
                .iter()
                .map(|(root, status)| Entry {
                    root: root.clone(),
                    status: status.clone(),
                    revision: browser.worktree_status_revision(root),
                    clean_head: browser.clean_worktree_heads.get(root).cloned(),
                })
                .collect();
            self.channel.publish(Snapshot {
                owner: self.owner,
                entries,
            });
            self.heartbeat = Some(now + Duration::from_secs(2));
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn follower_sees_edits_refreshes_and_takes_over_without_duplicate_watchers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("checkout");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
        let repo = crate::git::discover(&root).await.unwrap();
        let client = || {
            let mut browser = Browser::new(vec![]);
            browser
                .repositories
                .insert(repo.common_dir.clone(), repo.clone());
            let paths = targets(&browser);
            let monitor = SharedMonitor {
                channel: Channel::at(dir.path(), "status", &paths).unwrap(),
                targets: paths,
                ..Default::default()
            };
            (browser, monitor)
        };
        let (mut a, mut owner) = client();
        let (mut b, mut peer) = client();
        tokio::time::timeout(Duration::from_secs(15), async {
            for expected in [0, 1] {
                if expected == 1 {
                    std::fs::write(root.join("new"), "change").unwrap();
                }
                loop {
                    owner.tick(&mut a).await;
                    peer.tick(&mut b).await;
                    assert!(peer.local.is_none());
                    if b.worktree_status
                        .get(&root)
                        .is_some_and(|s| s.as_ref().is_ok_and(|c| c.files == expected))
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
            }
            let revision = b.worktree_status_revision(&root);
            b.invalidate_git();
            peer.tick(&mut b).await;
            while b.worktree_status_revision(&root) == revision {
                owner.tick(&mut a).await;
                peer.tick(&mut b).await;
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            owner.shutdown().await;
            peer.next = None;
            peer.tick(&mut b).await;
            assert!(peer.channel.owner() && peer.local.is_some());
            peer.shutdown().await;
        })
        .await
        .unwrap();
    }
}
