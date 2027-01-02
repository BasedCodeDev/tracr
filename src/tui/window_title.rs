//! Human-readable terminal titles. A title is never used as window identity.
use super::{Browser, View};
use crate::activity_animation::{FRAMES, INTERVAL, Indicator};
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
    time::Instant,
};

fn clean(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

fn title(browser: &Browser, view: &View) -> (String, Indicator) {
    let terminals = view.terminals.borrow();
    let active = terminals
        .active
        .and_then(|id| terminals.open_terminals().find(|s| s.id == id));
    let folder = active
        .map(|s| terminals.context_folder(s, browser))
        .or(match &browser.folder {
            super::FolderFilter::Path(path) => Some(path.as_path()),
            _ => browser.launch_folder.as_deref(),
        });
    let matched = folder.and_then(|folder| {
        browser
            .repositories
            .values()
            .flat_map(|r| r.worktrees.iter().map(move |w| (r, w)))
            .filter(|(_, w)| folder.starts_with(&w.path))
            .max_by_key(|(_, w)| w.path.components().count())
    });
    let project = matched
        .map(|(r, _)| clean(&crate::project::name(r)))
        .filter(|s| !s.is_empty());
    let branch = matched
        .and_then(|(_, w)| w.branch.as_deref())
        .map(|b| b.strip_prefix("refs/heads/").unwrap_or(b))
        .map(clean)
        .filter(|s| !s.is_empty());
    let branch = branch.map(|branch| {
        let glyph = match matched.and_then(|(_, w)| w.branch_status.as_ref()) {
            Some(crate::git::BranchStatus::Open) => "⑂ ",
            Some(crate::git::BranchStatus::Merged | crate::git::BranchStatus::Default) => "⑃ ",
            None => "",
        };
        format!("[{glyph}{branch}]")
    });
    let session = active
        .map(|s| clean(&terminals.display_title(s, browser)))
        .filter(|s| !s.is_empty());
    let fallback = folder
        .and_then(Path::file_name)
        .map(|s| clean(&s.to_string_lossy()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Tracr".into());
    let indicator = active
        .filter(|s| !s.is_closing())
        .map_or(Indicator::Static(""), |s| {
            let own = Indicator::from(terminals.conversation_display_status(s, browser));
            if own == Indicator::Static("")
                && terminals
                    .context_key(s, browser)
                    .is_some_and(|key| browser.linked_chat_running(key))
            {
                Indicator::Working
            } else {
                own
            }
        });
    (compose(project, branch, session, fallback), indicator)
}

fn compose(
    project: Option<String>,
    branch: Option<String>,
    session: Option<String>,
    fallback: String,
) -> String {
    let context = project.unwrap_or(fallback);
    [branch, Some(context), session]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

#[cfg(target_os = "linux")]
mod allocation {
    use std::{
        collections::hash_map::DefaultHasher,
        fs::{self, File, OpenOptions},
        hash::{Hash, Hasher},
        io,
        os::fd::AsRawFd,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
        path::PathBuf,
    };
    pub struct Reservation {
        _file: File,
        pub name: String,
    }
    fn path() -> io::Result<PathBuf> {
        let root = std::env::var_os("XDG_RUNTIME_DIR")
            .ok_or_else(|| io::Error::other("runtime directory unavailable"))?;
        let path = PathBuf::from(root).join("tracr-title-reservations");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .or_else(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    Ok(())
                } else {
                    Err(e)
                }
            })?;
        Ok(path)
    }
    fn current_titles() -> io::Result<Vec<String>> {
        let out = std::process::Command::new("hyprctl")
            .args(["-j", "clients"])
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other("compositor unavailable"));
        }
        let clients: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout)?;
        Ok(clients
            .iter()
            .filter_map(|c| c.get("title")?.as_str().map(str::to_owned))
            .collect())
    }
    pub fn reserve(base: &str) -> io::Result<Reservation> {
        let directory = path()?;
        let titles = if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            current_titles()?
        } else {
            Vec::new()
        };
        reserve_in(&directory, base, &titles)
    }
    fn reserve_in(
        directory: &std::path::Path,
        base: &str,
        titles: &[String],
    ) -> io::Result<Reservation> {
        for number in 0..10000 {
            let name = if number == 0 {
                base.to_owned()
            } else {
                format!("{base} [{number}]")
            };
            let mut hash = DefaultHasher::new();
            name.hash(&mut hash);
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
                .open(directory.join(format!("{:016x}", hash.finish())))?;
            // Each candidate remains locked for the lifetime of its view.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::WouldBlock {
                    continue;
                }
                return Err(error);
            }
            if titles.iter().any(|title| title == &name) {
                continue;
            }
            return Ok(Reservation { _file: file, name });
        }
        Err(io::Error::other("no title available"))
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn reservations_use_lowest_available_suffix_and_keep_existing_names() {
            let dir = tempfile::tempdir().unwrap();
            let existing = vec!["branch · session".to_string()];
            let first = reserve_in(dir.path(), "branch · session", &existing).unwrap();
            let second = reserve_in(dir.path(), "branch · session", &existing).unwrap();
            assert_eq!(first.name, "branch · session [1]");
            assert_eq!(second.name, "branch · session [2]");
            drop(first);
            let third = reserve_in(dir.path(), "branch · session", &existing).unwrap();
            assert_eq!(third.name, "branch · session [1]");
            assert_eq!(second.name, "branch · session [2]");
        }
        #[test]
        fn spinner_preserves_the_reserved_suffix() {
            use super::super::{FRAMES, Indicator, WindowTitle};
            let dir = tempfile::tempdir().unwrap();
            let _first = reserve_in(dir.path(), "topic", &[]).unwrap();
            let mut title = WindowTitle::new();
            title.reservation = Some(reserve_in(dir.path(), "topic", &[]).unwrap());
            title.indicator = Indicator::Working;
            let mut out = Vec::new();
            for (frame, prefix) in FRAMES.iter().enumerate() {
                title.frame = frame;
                title.emit(&mut out).unwrap();
                let push = if frame == 0 { "\x1b[22;2t" } else { "" };
                assert_eq!(
                    out,
                    format!("{push}\x1b]2;{prefix}topic [1]\x1b\\").as_bytes()
                );
                out.clear();
            }
            title.pushed = false; // The push was captured in memory.
        }

        #[test]
        fn simultaneous_reservations_do_not_share_a_title() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().to_owned();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
            let workers: Vec<_> = (0..2)
                .map(|_| {
                    let path = path.clone();
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        barrier.wait();
                        let reservation = reserve_in(&path, "same", &[]).unwrap();
                        barrier.wait();
                        reservation.name.clone()
                    })
                })
                .collect();
            barrier.wait();
            barrier.wait();
            let names: std::collections::BTreeSet<_> =
                workers.into_iter().map(|w| w.join().unwrap()).collect();
            assert_eq!(
                names,
                ["same".to_owned(), "same [1]".to_owned()]
                    .into_iter()
                    .collect()
            );
        }
        #[test]
        fn first_title_is_unadorned() {
            let dir = tempfile::tempdir().unwrap();
            let title = reserve_in(dir.path(), "main · session", &[]).unwrap();
            assert_eq!(title.name, "main · session");
        }
    }
}

pub(super) struct WindowTitle {
    base: Option<String>,
    indicator: Indicator,
    frame: usize,
    deadline: Option<Instant>,
    #[cfg(target_os = "linux")]
    reservation: Option<allocation::Reservation>,
    pushed: bool,
}
impl WindowTitle {
    pub fn new() -> Self {
        Self {
            base: None,
            indicator: Indicator::Static(""),
            frame: 0,
            deadline: None,
            #[cfg(target_os = "linux")]
            reservation: None,
            pushed: false,
        }
    }
    pub fn update(&mut self, browser: &Browser, view: &View) -> io::Result<()> {
        if !io::stdout().is_terminal() {
            return Ok(());
        }
        let (base, indicator) = title(browser, view);
        if self.base.as_ref() != Some(&base) {
            // Reserve the stable name once, independent of activity and animation.
            #[cfg(target_os = "linux")]
            {
                self.reservation = allocation::reserve(&base).ok();
            }
            self.base = Some(base);
        } else if self.indicator == indicator {
            return Ok(());
        }
        self.indicator = indicator;
        self.frame = 0;
        self.deadline = (indicator == Indicator::Working).then(|| Instant::now() + INTERVAL);
        self.emit(&mut io::stdout().lock())
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub fn tick(&mut self, now: Instant) -> io::Result<()> {
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            self.frame = (self.frame + 1) % FRAMES.len();
            self.deadline = Some(now + INTERVAL);
            self.emit(&mut io::stdout().lock())?;
        }
        Ok(())
    }

    pub(super) fn restore_after_probe(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.pushed {
            self.emit(out)?;
        }
        Ok(())
    }

    fn emit(&mut self, out: &mut impl Write) -> io::Result<()> {
        let prefix = match self.indicator {
            Indicator::Working => FRAMES[self.frame],
            Indicator::Static(prefix) => prefix,
        };
        #[cfg(target_os = "linux")]
        let name = self
            .reservation
            .as_ref()
            .map(|r| &r.name)
            .or(self.base.as_ref())
            .expect("title prepared before emit");
        #[cfg(not(target_os = "linux"))]
        let name = self.base.as_ref().unwrap();
        if !self.pushed {
            out.write_all(b"\x1b[22;2t")?;
            self.pushed = true;
        }
        write!(out, "\x1b]2;{prefix}{name}\x1b\\")?;
        out.flush()
    }
}
impl Drop for WindowTitle {
    fn drop(&mut self) {
        if self.pushed {
            let _ = io::stdout().write_all(b"\x1b[23;2t");
            let _ = io::stdout().flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn live_folder(browser: &mut Browser, key: &crate::domain::SessionKey, folder: &Path) {
        browser.apply(crate::browser::Update::Live {
            generation: browser.generation,
            source: 0,
            poll_started: Instant::now(),
            statuses: [(key.clone(), crate::domain::RuntimeStatus::Idle)].into(),
            folders: [(key.clone(), folder.to_owned())].into(),
            sessions: Default::default(),
            unsaved: Default::default(),
            titles: Default::default(),
            error: None,
        });
    }

    #[tokio::test]
    async fn open_terminal_follows_live_then_saved_relocation() {
        use crate::browser::Update;
        let mut browser = super::super::cleanup_tests::entry_fixture(1, 1);
        let mut row = browser.visible()[0].clone();
        let key = row.key.clone();
        let mut view = View::default();
        view.terminals
            .get_mut()
            .launch(
                &crate::domain::LaunchCommand {
                    executable: "/bin/sleep".into(),
                    args: vec!["30".into()],
                    cwd: row.cwd.clone().unwrap(),
                    env: vec![],
                },
                Some(key.clone()),
                "fixture".into(),
            )
            .unwrap();
        let id = view.terminals.borrow().active;
        assert!(title(&browser, &view).0.starts_with("tmp"));
        let destination = tempfile::tempdir().unwrap();
        let folder = destination.path();
        live_folder(&mut browser, &key, folder);
        let generation = browser.generation;
        let failed = || Update::Live {
            generation,
            source: 0,
            poll_started: Instant::now(),
            statuses: Default::default(),
            folders: Default::default(),
            sessions: Default::default(),
            unsaved: Default::default(),
            titles: Default::default(),
            error: Some("poll failed".into()),
        };
        browser.apply(failed());
        assert!(!browser.update_changes(&failed()));
        assert!(browser.sole_live_context_key(folder).is_none());
        assert!(
            title(&browser, &view)
                .0
                .starts_with(folder.file_name().unwrap().to_str().unwrap())
        );
        super::super::preview_shortcut(&browser, &mut view, false);
        assert_eq!(
            view.checkout_preview.checkout_owner().unwrap().folder,
            folder
        );
        view.checkout_preview.shutdown().await;

        live_folder(&mut browser, &key, Path::new("/recovered"));
        assert!(title(&browser, &view).0.starts_with("recovered"));
        browser.begin_refresh();
        row.cwd = Some(folder.to_owned());
        browser.apply(Update::Page {
            generation: browser.generation,
            source: 0,
            sessions: vec![row],
            warnings: vec![],
        });
        browser.apply(Update::Finished {
            generation: browser.generation,
            source: 0,
            error: None,
        });
        super::super::preview_shortcut(&browser, &mut view, true);
        let owner = view.checkout_preview.checkout_owner().unwrap();
        assert_eq!(owner.folder, folder);
        assert_eq!(owner.key, Some(key));
        assert_eq!(view.terminals.borrow().active, id);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn relocation_switches_running_preview_to_destination_launcher() {
        use super::super::preview_shortcut;
        use crossterm::event::{Event, KeyCode};
        use std::{fs, time::Duration};

        async fn wait_for(view: &mut View, ready: impl Fn(&View) -> bool) {
            tokio::time::timeout(Duration::from_secs(8), async {
                while !ready(view) {
                    view.checkout_preview.update(true).await;
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }

        fn dialog(view: &View) -> String {
            let mut screen =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
            screen
                .draw(|frame| view.checkout_preview.draw_dialog(frame, &str::to_owned))
                .unwrap();
            screen
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect()
        }

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let a = root.join("original");
        let b = root.join("destination");
        fs::create_dir(&a).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(&a)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.org",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["commit", "--allow-empty", "-m", "fixture"]);
        git(&["worktree", "add", "--detach", "../destination"]);
        let config = root.join("config.toml");
        for (path, marker) in [(&a, "first"), (&b, "second")] {
            crate::checkout_preview::set_override(
                path,
                &config,
                vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    format!("pwd -P > {marker} && exec sleep 30"),
                ],
            )
            .await
            .unwrap();
        }

        let mut browser = super::super::cleanup_tests::entry_fixture(1, 1);
        let key = browser.visible()[0].key.clone();
        let mut view = View::default();
        view.checkout_preview.set_config(Some(config));
        view.terminals
            .get_mut()
            .launch(
                &crate::domain::LaunchCommand {
                    executable: "/bin/sleep".into(),
                    args: vec!["30".into()],
                    cwd: a.clone(),
                    env: vec![],
                },
                Some(key.clone()),
                "fixture".into(),
            )
            .unwrap();
        let terminal = view.terminals.borrow().active;
        live_folder(&mut browser, &key, &a);
        preview_shortcut(&browser, &mut view, false);
        wait_for(&mut view, |v| v.checkout_preview.has_dialog()).await;
        let screen = dialog(&view);
        assert!(screen.contains("first"), "{screen}");
        view.checkout_preview
            .input(Event::Key(KeyCode::Enter.into()));
        wait_for(&mut view, |v| {
            a.join("first").exists() && v.checkout_preview.reviewing().is_some()
        })
        .await;
        let original = view.checkout_preview.reviewing().unwrap().1;
        view.checkout_preview.hide_checkout_run();
        preview_shortcut(&browser, &mut view, false);
        assert_eq!(view.checkout_preview.reviewing().unwrap().1, original);
        view.checkout_preview.hide_checkout_run();

        live_folder(&mut browser, &key, &b);
        preview_shortcut(&browser, &mut view, true);
        assert!(dialog(&view).contains("Stop and continue"));
        view.checkout_preview.input(Event::Key(KeyCode::Esc.into()));
        assert_eq!(view.checkout_preview.checkout_root(), Some(a.as_path()));
        live_folder(&mut browser, &key, &a);
        preview_shortcut(&browser, &mut view, false);
        assert_eq!(view.checkout_preview.reviewing().unwrap().1, original);
        view.checkout_preview.hide_checkout_run();
        live_folder(&mut browser, &key, &b);
        preview_shortcut(&browser, &mut view, false);
        assert!(dialog(&view).contains("Stop and continue"));
        for code in [KeyCode::Tab, KeyCode::Enter] {
            view.checkout_preview.input(Event::Key(code.into()));
        }
        wait_for(&mut view, |v| v.checkout_preview.has_dialog()).await;
        let screen = dialog(&view);
        assert!(screen.contains("second"), "{screen}");
        assert!(!b.join("second").exists());
        view.checkout_preview
            .input(Event::Key(KeyCode::Enter.into()));
        wait_for(&mut view, |_| {
            fs::read_to_string(b.join("second")).is_ok_and(|cwd| cwd.trim() == b.to_str().unwrap())
        })
        .await;
        assert_eq!(view.checkout_preview.checkout_root(), Some(b.as_path()));

        view.checkout_preview.hide_checkout_run();
        live_folder(&mut browser, &key, &a);
        preview_shortcut(&browser, &mut view, true);
        assert!(dialog(&view).contains("Stop and continue"));
        for code in [KeyCode::Tab, KeyCode::Enter] {
            view.checkout_preview.input(Event::Key(code.into()));
        }
        wait_for(&mut view, |v| v.checkout_preview.has_dialog()).await;
        let screen = dialog(&view);
        assert!(
            screen.contains("Edit preview") && screen.contains("first"),
            "{screen}"
        );
        assert_eq!(view.checkout_preview.checkout_owner().unwrap().folder, a);
        assert_eq!(view.terminals.borrow().active, terminal);
        view.checkout_preview.shutdown().await;
    }

    #[test]
    fn indicator_ignores_unrelated_terminals() {
        use crate::domain::RuntimeStatus;
        super::super::session_navigation::tests::paired_session(
            |browser, view, owner, command, id, key| {
                std::mem::swap(view.terminals.get_mut(), owner);
                let base = title(browser, view).0;
                for (runtime, expected) in [
                    (RuntimeStatus::Unknown, Indicator::Static("")),
                    (RuntimeStatus::Unloaded, Indicator::Static("")),
                    (RuntimeStatus::Idle, Indicator::Static("")),
                    (
                        RuntimeStatus::Waiting {
                            approval: false,
                            input: true,
                        },
                        Indicator::Static("? "),
                    ),
                    (RuntimeStatus::Error, Indicator::Static("! ")),
                    (RuntimeStatus::Running, Indicator::Working),
                ] {
                    browser.sources[0].live.insert(key.clone(), runtime);
                    assert_eq!(title(browser, view), (base.clone(), expected));
                }
                view.terminals
                    .get_mut()
                    .launch(command, None, "Other".into())
                    .unwrap();
                assert_eq!(title(browser, view).1, Indicator::Static(""));
                view.terminals.get_mut().active = Some(id);
                assert_eq!(title(browser, view).1, Indicator::Working);
                view.terminals.get_mut().background();
                assert_eq!(title(browser, view).1, Indicator::Static(""));
                std::mem::swap(view.terminals.get_mut(), owner);
            },
        );
    }

    #[test]
    fn attached_chats_share_work_but_keep_their_own_status() {
        use crate::{
            browser::Update,
            domain::{
                RuntimeStatus::{Idle, Running},
                Subagent,
            },
        };
        super::super::session_navigation::tests::paired_session(
            |browser, view, owner, command, main_id, main| {
                std::mem::swap(view.terminals.get_mut(), owner);
                let mut side = browser.saved_session(&main).unwrap();
                side.key.native_id = "side".into();
                side.attached_to_thread_id = Some(main.native_id.clone());
                let mut sibling = side.clone();
                sibling.key.native_id = "sibling".into();
                let mut agent = side.clone();
                agent.key.native_id = "agent".into();
                agent.subagent = Some(Subagent {
                    parent_id: agent.attached_to_thread_id.take(),
                    ..Default::default()
                });
                browser.apply(Update::StandaloneLive {
                    generation: browser.generation,
                    source: 0,
                    poll_started: Instant::now(),
                    threads: [side.clone(), sibling.clone(), agent]
                        .into_iter()
                        .map(|row| (row.key.clone(), (Running, Some(row))))
                        .collect(),
                    waiting: Default::default(),
                });
                browser.sources[0].live.insert(main.clone(), Idle);
                let base = title(browser, view).0;
                assert_eq!(title(browser, view), (base.clone(), Indicator::Working));
                assert_eq!(browser.runtime_status(&main), Idle);
                browser.reviewing.insert(main.clone());
                assert_eq!(title(browser, view).1, Indicator::Static("▶ "));
                browser.reviewing.clear();

                browser.sources[0].live.insert(side.key.clone(), Idle);
                assert_eq!(title(browser, view).1, Indicator::Working);
                view.terminals
                    .get_mut()
                    .launch(command, Some(side.key), "Side".into())
                    .unwrap();
                assert_eq!(title(browser, view).1, Indicator::Working);
                browser.sources[0].live.insert(sibling.key, Idle);
                assert_eq!(title(browser, view).1, Indicator::Static(""));
                browser.sources[0].live.insert(main.clone(), Running);
                assert_eq!(title(browser, view).1, Indicator::Working);
                view.terminals.get_mut().active = Some(main_id);
                browser.sources[0].live.insert(main, Idle);
                assert_eq!(title(browser, view), (base, Indicator::Static("")));
                std::mem::swap(view.terminals.get_mut(), owner);
            },
        );
    }

    #[test]
    fn focus_probe_restores_an_unchanged_title_without_another_push() {
        let mut title = WindowTitle::new();
        let mut out = Vec::new();
        title.restore_after_probe(&mut out).unwrap();
        assert!(out.is_empty());
        title.base = Some("Project · Aliases".into());
        title.emit(&mut out).unwrap();
        out.clear();
        title.restore_after_probe(&mut out).unwrap();
        title.pushed = false;
        assert_eq!(out, "\x1b]2;Project · Aliases\x1b\\".as_bytes());
    }

    #[test]
    fn title_places_branch_before_session_and_handles_missing_context() {
        assert_eq!(
            compose(
                Some("project".into()),
                Some("[⑂ topic]".into()),
                Some("Conversation".into()),
                "project".into()
            ),
            "[⑂ topic] · project · Conversation"
        );
        assert_eq!(
            compose(None, None, Some("Conversation".into()), "project".into()),
            "project · Conversation"
        );
        assert_eq!(compose(None, None, None, "Tracr".into()), "Tracr");
        assert_eq!(clean("a\x1b]2;bad\x07"), "a]2;bad");
    }
}
