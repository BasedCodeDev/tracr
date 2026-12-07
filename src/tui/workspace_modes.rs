use super::*;
use crate::workspace::Workspace;

#[derive(Default)]
pub struct State {
    pub(super) active: Option<Workspace>,
    pub(super) pending: Option<PathBuf>,
    pub(super) startup: bool,
    pub(super) handed_off: Option<PathBuf>,
    return_to: Option<ReturnTo>,
    resolution: Option<Resolution>,
}

struct Resolution {
    path: PathBuf,
    handoff: bool,
    startup_notice: Option<String>,
    tasks: tokio::task::JoinSet<Result<Option<Workspace>, String>>,
}

impl State {
    fn start_resolution(&mut self, path: PathBuf, handoff: bool, startup_notice: Option<String>) {
        let mut tasks = tokio::task::JoinSet::new();
        let selected = path.clone();
        tasks.spawn(async move { Workspace::resolve(&selected).await });
        self.resolution = Some(Resolution {
            path,
            handoff,
            startup_notice,
            tasks,
        });
    }

    pub(super) fn resolving(&self) -> bool {
        self.resolution.is_some()
    }

    pub(super) fn receiving(&self) -> bool {
        self.resolution.as_ref().is_some_and(|job| job.handoff)
    }

    pub(super) fn cancel_resolution(&mut self) {
        self.pending = None;
        self.startup = false;
        self.resolution = None;
    }

    pub(super) async fn shutdown(&mut self) {
        if let Some(mut resolution) = self.resolution.take() {
            resolution.tasks.shutdown().await;
        }
    }
}

struct ReturnTo {
    folder: FolderFilter,
    focus_root: Option<PathBuf>,
    selected: Option<crate::domain::SessionKey>,
}

impl View {
    pub(super) fn chooser_open(&self) -> bool {
        self.drawer_open && self.context() == 0
    }

    pub(super) fn can_open_git(&self) -> bool {
        self.workspace
            .active
            .as_ref()
            .and_then(Workspace::common_dir)
            .is_some()
    }

    pub(super) fn select_workspace_mode(&mut self, browser: &mut Browser, tab: usize) -> bool {
        if tab != 0 && self.workspace.active.is_none() {
            self.select_workspace_mode(browser, 0);
            self.message = Some("Open a workspace first.".into());
            return false;
        }
        if tab == 2 && !self.can_open_git() {
            self.message = Some("This workspace has no Git repository.".into());
            return false;
        }

        if tab == 0 {
            if !self.chooser_open() {
                if self.workspace.receiving() {
                    self.workspace.cancel_resolution();
                }
                self.workspace.return_to = Some(ReturnTo {
                    folder: browser.folder.clone(),
                    focus_root: browser.focus_root.clone(),
                    selected: browser.selected.clone(),
                });
                if let Some(workspace) = &self.workspace.active {
                    browser.open_folder(workspace.selected_path.clone());
                }
                self.folder_navigation.selected_child = None;
                self.folder_rows_snapshot = None;
            }
        } else {
            self.workspace.cancel_resolution();
            self.restore_workspace_location(browser);
            if let Some(workspace) = &self.workspace.active
                && !matches!(&browser.folder, FolderFilter::Path(path) if path == &workspace.selected_path)
            {
                browser.select_folder(FolderFilter::Path(workspace.selected_path.clone()));
            }
        }
        self.message = None;
        self.show_workspace_tab(tab);
        true
    }

    fn restore_workspace_location(&mut self, browser: &mut Browser) {
        let Some(previous) = self.workspace.return_to.take() else {
            return;
        };
        browser.select_folder(previous.folder);
        browser.focus_root = previous.focus_root;
        browser.selected = previous.selected;
        self.folder_rows_snapshot = None;
    }

    pub(super) fn cancel_workspace_chooser(&mut self, browser: &mut Browser) {
        self.workspace.cancel_resolution();
        self.message = None;
        self.restore_workspace_location(browser);
        self.project_filter = Default::default();
        if self.drawer_open
            && self.workspace.active.is_some()
            && self.terminals.borrow().active.is_some()
        {
            self.toggle_drawer();
        }
    }

    pub(super) fn request_workspace(&mut self, path: PathBuf) {
        self.workspace.cancel_resolution();
        self.workspace.pending = Some(path);
    }
}

pub(super) fn receive_context(view: &mut View) {
    if let Some(path) = view.workspace.handed_off.take() {
        view.workspace.start_resolution(path, true, None);
    } else {
        view.show_workspace_tab(0);
    }
}

pub(super) fn poll_resolution(browser: &mut Browser, view: &mut View) -> bool {
    let started = if let Some(path) = view.workspace.pending.take() {
        let startup_notice = std::mem::take(&mut view.workspace.startup)
            .then(|| view.message.clone())
            .flatten();
        view.workspace.start_resolution(path, false, startup_notice);
        true
    } else {
        false
    };
    if view.modal_open() || view.checkout_modal().is_some() {
        return started;
    }

    let Some(result) = view
        .workspace
        .resolution
        .as_mut()
        .and_then(|job| job.tasks.try_join_next())
    else {
        return started;
    };
    let job = view
        .workspace
        .resolution
        .take()
        .expect("finished workspace resolution");
    let result = result.unwrap_or_else(|error| Err(format!("Could not open workspace: {error}")));
    if job.handoff {
        finish_handoff(job.path, result, view);
    } else {
        finish_open(job.path, result, browser, view);
        if view.message.is_none() {
            view.message = job.startup_notice;
        }
    }
    true
}

fn finish_handoff(path: PathBuf, result: Result<Option<Workspace>, String>, view: &mut View) {
    match result {
        Ok(Some(workspace)) => {
            let has_git = workspace.common_dir().is_some();
            view.workspace.active = Some(workspace);
            if view.context() == 2 && !has_git {
                view.show_workspace_tab(1);
            }
        }
        Ok(None) => {
            view.show_workspace_tab(0);
            view.message = Some(format!("Folder not found: {}", path.display()));
        }
        Err(error) => {
            view.show_workspace_tab(0);
            view.message = Some(error);
        }
    }
}

#[cfg(test)]
pub(super) async fn open(path: PathBuf, browser: &mut Browser, view: &mut View) {
    let result = Workspace::resolve(&path).await;
    finish_open(path, result, browser, view);
}

fn finish_open(
    path: PathBuf,
    result: Result<Option<Workspace>, String>,
    browser: &mut Browser,
    view: &mut View,
) {
    let resolved = match result {
        Ok(Some(workspace)) => workspace,
        Ok(None) => {
            if view.workspace.active.is_none()
                && matches!(&browser.folder, FolderFilter::Path(candidate) if candidate == &path)
                && let Some(parent) = path.ancestors().skip(1).find(|ancestor| ancestor.is_dir())
            {
                browser.open_folder(parent.to_owned());
            }
            view.message = Some(format!("Folder not found: {}", path.display()));
            return;
        }
        Err(error) => {
            view.message = Some(error);
            return;
        }
    };
    let same = view.workspace.active.as_ref().is_some_and(|active| {
        active.root == resolved.root && active.common_dir() == resolved.common_dir()
    });
    if !same {
        view.search_query.clear();
        view.search_selected = None;
        view.selected_session_terminal = None;
        view.search_page.get_mut().clear();
        view.mouse_scroll.remove(mouse::Surface::Sessions);
    }
    view.folder_navigation = Default::default();
    view.folder_rows_snapshot = None;
    view.workspace.return_to = None;
    view.workspace.active = Some(resolved);
    browser.open_folder(path);
    view.select_workspace_mode(browser, 1);
    if view.error_dialog.is_none()
        && !creation_sources(browser).is_empty()
        && let Some(target) = view
            .workspace
            .active
            .as_ref()
            .and_then(Workspace::setup_target)
    {
        match startup_project_prompt(target, browser.state_path.as_deref()) {
            Ok(Some(dialog)) => view.error_dialog = Some(dialog),
            Ok(None) => {}
            Err(error) => view.message = Some(format!("Project setup: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::tests::git_fixture;

    fn screen(browser: &Browser, view: &View) -> String {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(112, 25)).unwrap();
        terminal.draw(|frame| draw(frame, browser, view)).unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn border_path_tracks_the_candidate_filter_result_or_open_workspace_root() {
        let mut browser = super::super::cleanup_tests::entry_fixture(1, 1);
        let candidate = PathBuf::from("/places/another-candidate");
        browser.open_folder(candidate.clone());
        let mut view = View::default();
        view.show_workspace_tab(0);
        view.workspace_keyboard.alt_down = 1;
        let header = |width, browser: &Browser, view: &View| {
            let mut terminal =
                Terminal::new(ratatui::backend::TestBackend::new(width, 18)).unwrap();
            terminal.draw(|frame| draw(frame, browser, view)).unwrap();
            let buffer = terminal.backend().buffer();
            let shell = workspace_shell_rect(buffer.area);
            (shell.x..shell.right())
                .map(|x| buffer[(x, shell.y)].symbol())
                .collect::<String>()
        };
        let startup = header(100, &browser, &view);
        assert!(startup.contains("1 · Projects"));
        assert!(!startup.contains("2 · ") && !startup.contains("3 · "));
        assert!(startup.ends_with("/places/another-candidate╮"));
        view.project_filter.query = "tmp".into();
        assert!(header(100, &browser, &view).ends_with("/tmp╮"));
        assert!(screen(&browser, &view).contains("Filter: tmp"));
        view.project_filter = Default::default();
        let root = PathBuf::from("/very/long/path/to/a/workspace/root");
        let mut workspace = Workspace::for_test(root.clone(), Some(root.join(".git")));
        workspace.selected_path = root.join("nested");
        view.workspace.active = Some(workspace);
        view.workspace_keyboard.alt_down = 0;
        assert!(
            header(100, &browser, &view)
                .starts_with("╭─[  Projects  ]─[  Sessions  ]─[    Git     ]─")
        );
        view.workspace_keyboard.alt_down = 1;
        assert!(
            header(100, &browser, &view)
                .starts_with("╭─[1 · Projects]─[2 · Sessions]─[  3 · Git   ]─")
        );
        for tab in [1, 2] {
            view.show_workspace_tab(tab);
            assert!(header(100, &browser, &view).ends_with("/very/long/path/to/a/workspace/root╮"));
            let narrow = header(48, &browser, &view);
            assert!(
                narrow.contains("3 · Git") && narrow.contains('…') && narrow.ends_with("root╮"),
                "{narrow}"
            );
        }
    }

    #[tokio::test]
    async fn chooser_confirmation_enables_scoped_modes_and_escape_returns_to_the_terminal_or_projects()
     {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("workspace-context");
        std::fs::create_dir(&checkout).unwrap();
        git_fixture(&checkout, &["init"]);
        let candidate = root.path().join("another-candidate");
        std::fs::create_dir(&candidate).unwrap();

        let mut browser = Browser::new(vec![]);
        browser.open_folder(checkout.clone());
        let mut view = View::default();
        view.show_workspace_tab(0);
        assert!(!view.select_workspace_mode(&mut browser, 1));
        assert!(view.error_dialog.is_none());
        let startup = screen(&browser, &view);
        assert!(startup.contains("Projects"));
        assert!(!startup.contains("Sessions"));
        assert!(!startup.contains("Git Worktrees"));

        assert_eq!(
            handle_key(&mut browser, &mut view, KeyCode::Enter.into()),
            Action::Continue
        );
        let path = view.workspace.pending.take().unwrap();
        assert_eq!(path, checkout);
        open(path, &mut browser, &mut view).await;
        assert_eq!(view.context(), 1);
        assert!(view.creation_folder.is_none());
        assert!(screen(&browser, &view).contains("Sessions"));

        assert!(view.select_workspace_mode(&mut browser, 2));
        assert!(view.select_workspace_mode(&mut browser, 0));
        browser.open_folder(candidate);
        assert_eq!(view.workspace.active.as_ref().unwrap().root, checkout);
        assert!(!screen(&browser, &view).contains("Git Worktrees"));
        handle_key(&mut browser, &mut view, KeyCode::Esc.into());
        assert!(view.chooser_open());
        for tab in [1, 2] {
            assert!(view.select_workspace_mode(&mut browser, tab));
            handle_key(&mut browser, &mut view, KeyCode::Esc.into());
            assert!(view.chooser_open());
        }
        view.select_workspace_mode(&mut browser, 1);
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Char('`'), KeyModifiers::ALT),
        );
        assert!(view.open_sessions.is_some());
        handle_key(&mut browser, &mut view, KeyCode::Esc.into());
        assert!(view.open_sessions.is_none() && view.chooser_open());
        view.terminals.get_mut().active = Some(7);
        handle_key(&mut browser, &mut view, KeyCode::Esc.into());
        assert!(!view.drawer_open);
        assert_eq!(browser.folder, FolderFilter::Path(checkout));
    }

    #[tokio::test]
    async fn cancel_discards_a_pending_open_and_direct_launch_keeps_its_notice() {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("workspace");
        std::fs::create_dir(&checkout).unwrap();
        git_fixture(&checkout, &["init"]);
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        view.show_workspace_tab(0);
        view.request_workspace(checkout.clone());
        assert!(poll_resolution(&mut browser, &mut view));
        view.cancel_workspace_chooser(&mut browser);
        assert!(!view.workspace.resolving());
        assert!(!poll_resolution(&mut browser, &mut view));
        assert!(view.workspace.active.is_none());

        view.request_workspace(checkout.clone());
        view.workspace.startup = true;
        view.message = Some("Unfinished relocation".to_owned());
        tokio::time::timeout(Duration::from_secs(5), async {
            while view.workspace.active.is_none() {
                poll_resolution(&mut browser, &mut view);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("workspace resolution completed");
        assert_eq!(view.context(), 1);
        assert_eq!(view.workspace.active.as_ref().unwrap().root, checkout);
        assert_eq!(view.message.as_deref(), Some("Unfinished relocation"));
    }

    #[tokio::test]
    async fn missing_path_leaves_the_workspace_chooser_open() {
        let root = tempfile::tempdir().unwrap();
        let absent = root.path().join("missing");
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        view.show_workspace_tab(0);
        open(absent, &mut browser, &mut view).await;
        assert_eq!(view.context(), 0);
        assert!(view.workspace.active.is_none());
        assert!(view.error_dialog.is_none());
        assert!(view.message.as_ref().unwrap().contains("Folder not found"));
    }
}
