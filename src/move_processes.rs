//! A saved move never implies consent to close a client. Keep this review in
//! memory only, including during journal recovery.
use crate::{domain::SessionKey, providers::codex_standalone::Process};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
struct Client {
    process: Process,
    terminal: u64,
    activity: Option<crate::domain::RuntimeStatus>,
    started: Option<u64>,
    executable: (u64, u64),
    daemon: Process,
    cwd: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Review {
    moves: Vec<(SessionKey, i64, PathBuf, PathBuf)>,
    clients: Vec<(SessionKey, Client)>,
    warnings: Vec<String>,
    inaccessible: usize,
    end: bool,
}

#[derive(Default)]
pub(crate) struct Report {
    pub text: String,
    pub needs_dialog: bool,
}

impl Review {
    pub fn add(&mut self, key: &SessionKey, created: i64, old: &Path, target: &Path) {
        if old != target {
            self.moves.push((
                key.clone(),
                created,
                old.canonicalize().unwrap_or_else(|_| old.into()),
                target.into(),
            ));
        }
    }

    #[cfg(target_os = "linux")]
    fn candidates(&self, cwd: &Path) -> impl Iterator<Item = &SessionKey> {
        // The destination is often an ancestor of a nested worktree.
        // Only exclude it when it is itself inside the old directory.
        self.moves
            .iter()
            .filter(move |(_, _, old, target)| {
                cwd.starts_with(old) && !(target.starts_with(old) && cwd.starts_with(target))
            })
            .map(|(key, _, _, _)| key)
    }

    pub fn refresh(&mut self, home: &Path) {
        self.clients.clear();
        self.warnings.clear();
        self.inaccessible = 0;
        if self.moves.is_empty() {
            return;
        }
        #[cfg(target_os = "linux")]
        if let Err(error) = linux::scan(self, home) {
            self.warnings.push(format!("Process inventory incomplete ({error}). Check the old directory before removing it."));
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = home;
            self.warnings.push("Process ownership unavailable on this platform. Check the old directory before removing it.".into());
        }
    }

    pub fn token(&self) -> Option<String> {
        use std::hash::{Hash, Hasher};
        if self.clients.is_empty() {
            return None;
        }
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        serde_json::to_vec(&(&self.moves, &self.clients))
            .ok()?
            .hash(&mut hash);
        Some(format!("{:016x}", hash.finish()))
    }

    pub fn approve(&mut self, token: Option<&str>) -> Result<(), String> {
        self.end = false;
        if let Some(token) = token {
            if self.token().as_deref() != Some(token) {
                return Err(
                    "Client approval does not match. Run --dry-run and review the current clients."
                        .into(),
                );
            }
            self.end = true;
        }
        Ok(())
    }

    pub fn toggle(&mut self) {
        if !self.clients.is_empty() {
            self.end = !self.end;
        }
    }

    fn lines(&self) -> Vec<String> {
        let mut lines = self.warnings.clone();
        if self.inaccessible > 0 {
            lines.push(format!(
                "Could not inspect {} process directories. Ownership unknown.",
                self.inaccessible
            ));
        }
        for (key, client) in &self.clients {
            lines.push(format!("{} · Tracr Codex client PID {} in {}. Closing disconnects this terminal and may lose unsent input. Resume at the destination.",key.native_id,client.process.pid,client.cwd.display()));
        }
        lines
    }

    pub fn cli_description(&self) -> String {
        let mut lines = self.lines();
        if !self.clients.is_empty() {
            lines.push(
                if self.end {
                    "End matching clients after move."
                } else {
                    "Leave running unless --end-clients matches the preview token."
                }
                .into(),
            );
        }
        lines.join("\n")
    }

    pub fn description(&self) -> String {
        let mut lines = self.lines();
        if !self.clients.is_empty() {
            lines.push(
                if self.end {
                    "[x] End listed clients after move (e to leave running)"
                } else {
                    "[ ] Leave running in old directory (e to end listed clients)"
                }
                .into(),
            );
        }
        lines.join("\n")
    }

    #[cfg(target_os = "linux")]
    fn still_approved(&self, key: &SessionKey, client: &Client) -> bool {
        self.end && self.clients.iter().any(|(k, c)| k == key && c == client)
    }

    pub async fn finish(mut self, home: &Path) -> Report {
        let mut results = vec![];
        for (key, client) in self.clients.clone() {
            #[cfg(target_os = "linux")]
            if self.end {
                let outcome = linux::end(&mut self, home, &key, &client).await;
                results.push(format!(
                    "{} · client PID {} · {}",
                    key.native_id, client.process.pid, outcome
                ));
            }
            #[cfg(not(target_os = "linux"))]
            let _ = (&key, &client);
        }
        self.refresh(home);
        self.report(results)
    }

    fn report(&self, mut results: Vec<String>) -> Report {
        // Unreadable cwd links alone have no established connection to this move.
        let needs_dialog =
            !results.is_empty() || !self.warnings.is_empty() || !self.clients.is_empty();
        results.extend(self.lines());
        if !self.warnings.is_empty() || !self.clients.is_empty() {
            results.push("Check remaining processes and close or relocate them before removing the old directory.".into());
        }
        if self.inaccessible > 0 && !needs_dialog {
            results.push("Check before removing the old directory.".into());
        }
        Report {
            text: results.join(if needs_dialog { "\n" } else { " " }),
            needs_dialog,
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::{
        providers::{
            codex,
            codex_standalone::{exact_writer, group_writers, process},
        },
        terminal_host,
    };
    use std::{
        fs, io,
        os::{
            fd::{FromRawFd, OwnedFd},
            unix::fs::MetadataExt,
        },
        time::Duration,
    };

    fn caller(pid: u32) -> bool {
        let mut current = std::process::id();
        while current > 1 {
            if current == pid {
                return true;
            }
            let Ok(identity) = process(current) else {
                return true;
            };
            current = identity.parent;
        }
        false
    }

    fn hosted<'a>(
        home: &Path,
        key: &SessionKey,
        identity: &Process,
        catalog: &'a (u32, Vec<terminal_host::Terminal>),
        daemon: Option<&Process>,
    ) -> Option<&'a terminal_host::Terminal> {
        let (host, terminals) = catalog;
        let pid = identity.pid;
        if identity.parent != *host
            || identity.group != pid
            || std::env::var("CODEX_THREAD_ID").ok().as_ref() == Some(&key.native_id)
        {
            return None;
        }
        let mut matches = terminals.iter().filter(|t| t.group_pid == Some(pid));
        let t = matches.next()?;
        if matches.next().is_some()
            || t.key.as_ref() != Some(key)
            || matches!(
                t.codex_activity,
                Some(crate::domain::RuntimeStatus::Waiting { .. })
            )
            || t.closing
            || t.switched_conversation
            || t.title_thread
                .iter()
                .chain(&t.observed_threads)
                .any(|thread| !thread.matches_key(key))
            || exact_writer(home, &key.native_id).ok()?? != *daemon?
        {
            return None;
        }
        let writers = group_writers(home, pid).ok()?;
        (writers.leader == *identity && writers.conversations.is_empty()).then_some(t)
    }

    pub(super) fn scan(review: &mut Review, home: &Path) -> io::Result<()> {
        let mut catalog = None;
        let mut daemon = None;
        for entry in fs::read_dir("/proc")? {
            let entry = entry?;
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            if entry
                .metadata()
                .is_ok_and(|m| m.uid() != unsafe { libc::geteuid() })
            {
                continue;
            }
            let cwd = match fs::read_link(entry.path().join("cwd")) {
                Ok(path) => path,
                Err(e) => {
                    if e.kind() != io::ErrorKind::NotFound {
                        review.inaccessible += 1
                    }
                    continue;
                }
            };
            if review.candidates(&cwd).next().is_none() {
                continue;
            }
            let Ok(identity) = process(pid) else { continue };
            let name = fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
            let why = if caller(pid) {
                "caller or ancestor"
            } else {
                let data = catalog.get_or_insert_with(|| terminal_host::move_catalog().ok());
                let daemon = daemon
                    .get_or_insert_with(|| codex::daemon_pid(home).and_then(|p| process(p).ok()))
                    .as_ref();
                let candidate = data.as_ref().and_then(|catalog| {
                    review.candidates(&cwd).find_map(|session| {
                        hosted(home, session, &identity, catalog, daemon)
                            .map(|t| (session.clone(), t))
                    })
                });
                if let (Some((session, t)), Some(owner)) = (candidate, daemon)
                    && let Ok(exe) = fs::metadata(entry.path().join("exe"))
                {
                    review.clients.push((
                        session,
                        Client {
                            process: identity,
                            terminal: t.id,
                            activity: t.codex_activity,
                            started: t.codex_started_at,
                            executable: (exe.dev(), exe.ino()),
                            daemon: owner.clone(),
                            cwd,
                        },
                    ));
                    continue;
                }
                if daemon.is_some_and(|p| p.pid == identity.parent || p.pid == pid) {
                    "shared daemon or unattributed helper"
                } else {
                    "unverified ownership"
                }
            };
            review.warnings.push(format!(
                "PID {pid} {:?} in {} · {why}, leave running",
                name.trim(),
                cwd.display()
            ));
        }
        review.clients.sort_by_key(|(_, client)| client.process.pid);
        Ok(())
    }

    pub(super) async fn end(
        review: &mut Review,
        home: &Path,
        key: &SessionKey,
        client: &Client,
    ) -> String {
        let pid = client.process.pid;
        // Pin first, then repeat every attribution check. Never signal a
        // numeric PID or the entire group, including on unsupported kernels.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32;
        if fd < 0 {
            return format!(
                "No action, cannot pin identity ({})",
                io::Error::last_os_error()
            );
        }
        let _fd = unsafe { OwnedFd::from_raw_fd(fd) };
        review.refresh(home);
        if !review.still_approved(key, client)
            || process(pid).as_ref().ok() != Some(&client.process)
            || fs::read_link(format!("/proc/{pid}/cwd")).ok().as_ref() != Some(&client.cwd)
        {
            return "No action, directory or ownership changed. Review again.".into();
        }
        if unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd,
                libc::SIGTERM,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        } != 0
        {
            return format!("Could not close ({})", io::Error::last_os_error());
        }
        for _ in 0..10 {
            let mut poll = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut poll, 1, 0) } == 1 && poll.revents & libc::POLLIN != 0 {
                return "Exit verified. Resume at the destination.".into();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        "Exit unverified. Check the terminal before retrying.".into()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unreadable_directories_alone_are_non_modal() {
        let mut review = Review {
            inaccessible: 2,
            ..Review::default()
        };
        let report = review.report(vec![]);
        assert!(!report.needs_dialog);
        assert!(
            report
                .text
                .contains("Could not inspect 2 process directories")
        );
        assert!(review.report(vec!["Exit verified".into()]).needs_dialog);
        review
            .warnings
            .push("PID 42 in /old · unverified ownership".into());
        let report = review.report(vec![]);
        assert!(report.needs_dialog);
        assert!(report.text.contains("PID 42"));
        assert!(report.text.contains("Ownership unknown"));
    }

    #[test]
    fn nested_worktree_and_shared_folder_preserve_all_candidate_sessions() {
        let key: SessionKey = serde_json::from_value(
            json!({"provider":"codex","source_id":"test","native_id":"parent"}),
        )
        .unwrap();
        let mut review = Review::default();
        let old = Path::new("/repo/.worktrees/feature");
        let new = Path::new("/repo");
        review.add(&key, 1, old, new);
        let child = SessionKey {
            native_id: "child".into(),
            ..key.clone()
        };
        review.add(&child, 2, old, new);
        assert_eq!(
            review.candidates(&old.join("src")).collect::<Vec<_>>(),
            vec![&key, &child]
        );
        assert_eq!(review.candidates(new).count(), 0);
        let mut reverse = Review::default();
        reverse.add(&key, 1, new, old);
        assert_eq!(reverse.candidates(old).count(), 0);
    }

    #[test]
    fn stale_identity_reconnect_and_cancel_invalidate_approval() {
        let key: SessionKey = serde_json::from_value(
            json!({"provider":"codex","source_id":"test","native_id":"session"}),
        )
        .unwrap();
        let process = |started: u64| {
            serde_json::from_value(json!({"pid":42,"parent":12,"group":42,"started":started}))
                .unwrap()
        };
        let reviewed = Client {
            process: process(23),
            terminal: 8,
            daemon: process(19),
            cwd: "/old".into(),
            activity: None,
            started: None,
            executable: (1, 2),
        };
        let mut review = Review::default();
        review.add(&key, 100, Path::new("/old"), Path::new("/new"));
        review.clients.push((key.clone(), reviewed.clone()));
        assert!(!review.still_approved(&key, &reviewed));
        let token = review.token().unwrap();
        review.approve(Some(&token)).unwrap();
        assert!(review.still_approved(&key, &reviewed));
        review.toggle();
        assert!(!review.still_approved(&key, &reviewed));
        review.toggle();
        for changed in [
            Client {
                process: process(24),
                ..reviewed.clone()
            },
            Client {
                daemon: process(25),
                ..reviewed.clone()
            },
            Client {
                terminal: 9,
                ..reviewed.clone()
            },
            Client {
                activity: Some(crate::domain::RuntimeStatus::Running),
                ..reviewed.clone()
            },
            Client {
                cwd: "/new".into(),
                ..reviewed.clone()
            },
        ] {
            review.end = true;
            review.clients[0].1 = changed;
            assert!(!review.still_approved(&key, &reviewed));
            assert!(review.approve(Some(&token)).is_err());
        }
        review.clients.clear();
        assert!(!review.still_approved(&key, &reviewed));
    }
}
