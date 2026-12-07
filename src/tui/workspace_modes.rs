use super::*;
use crate::workspace::Workspace;

#[derive(Default)]
pub struct State {
    pub(super) active: Option<Workspace>,
    pub(super) pending: Option<PathBuf>,
    pub(super) handed_off: Option<PathBuf>,
    return_to: Option<ReturnTo>,
}

struct ReturnTo {
    tab: usize,
    drawer_open: bool,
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
                self.workspace.return_to = Some(ReturnTo {
                    tab: self.content_tab(),
                    drawer_open: self.drawer_open,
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

    fn restore_workspace_location(&mut self, browser: &mut Browser) -> Option<(usize, bool)> {
        let previous = self.workspace.return_to.take()?;
        browser.select_folder(previous.folder);
        browser.focus_root = previous.focus_root;
        browser.selected = previous.selected;
        self.folder_rows_snapshot = None;
        Some((previous.tab, previous.drawer_open))
    }

    pub(super) fn cancel_workspace_chooser(&mut self, browser: &mut Browser) {
        self.message = None;
        let Some((tab, was_open)) = self.restore_workspace_location(browser) else {
            if self.workspace.active.is_some() {
                self.select_workspace_mode(browser, self.content_tab());
            } else {
                self.toggle_drawer();
            }
            return;
        };
        if was_open {
            self.show_workspace_tab(tab);
        } else if self.terminals.borrow().active.is_some() {
            self.toggle_drawer();
        } else if self.workspace.active.is_some() {
            self.select_workspace_mode(browser, tab);
        }
    }

    pub(super) fn request_workspace(&mut self, path: PathBuf) {
        self.workspace.pending = Some(path);
    }
}

pub(super) async fn receive_context(view: &mut View) {
    let Some(path) = view.workspace.handed_off.take() else {
        view.show_workspace_tab(0);
        return;
    };
    match Workspace::resolve(&path).await {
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

pub(super) async fn open(path: PathBuf, browser: &mut Browser, view: &mut View) {
    let resolved = match Workspace::resolve(&path).await {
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
    view.search_control = 4;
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

    #[tokio::test]
    async fn chooser_confirmation_enables_the_scoped_modes_and_escape_restores_them() {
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
        assert!(startup.contains("Open Workspace"));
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
        assert_eq!(view.context(), 2);
        assert_eq!(browser.folder, FolderFilter::Path(checkout));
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
