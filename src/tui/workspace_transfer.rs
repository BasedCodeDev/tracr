//! Workspace menu state carried between controlling terminal views.
use super::*;
use crate::domain::SessionKey;
use crate::terminal_host::{
    NavigationTarget, OsPath, WorkspaceGitRow, WorkspaceHandoff, WorkspaceRow, WorkspaceTab,
};

#[derive(Default)]
pub struct Layers {
    suspended: Vec<Suspended>,
    pub(super) preview_covered: bool,
    pub(super) git_row: Option<crate::git_sessions::Selection>,
}

impl Layers {
    pub(super) fn depth(&self) -> usize {
        self.suspended.len()
    }

    pub(super) fn mutation_running(&self) -> bool {
        self.suspended.iter().any(|layer| {
            layer.release.as_ref().is_some_and(|m| m.executing())
                || layer.discard.as_ref().is_some_and(|m| m.executing())
                || layer.menu.as_ref().is_some_and(|menu| {
                    menu.dialogs
                        .worktree_create
                        .as_ref()
                        .is_some_and(|m| m.executing)
                })
        })
    }
}

struct Suspended {
    menu: Option<MenuState>,
    was_open: bool,
    editor: Option<bindings::Editor>,
    release: Option<crate::session_release_ui::Modal>,
    discard: Option<crate::worktree_discard_ui::Modal>,
    jump: Option<session_navigation::JumpFailure>,
    preview_covered: bool,
}

struct MenuState {
    dialogs: AreaDialogs,
    tab: usize,
    content: usize,
    keyboard: workspace_keyboard::State,
    deep: bool,
    archived: bool,
    global: bool,
    selected_folder: Option<PathBuf>,
    folder: FolderFilter,
    focus_root: Option<PathBuf>,
    expanded: BTreeSet<PathBuf>,
    initial_folder: Option<PathBuf>,
    groups: std::collections::BTreeMap<SessionKey, bool>,
    selected: Option<SessionKey>,
    navigation: FolderNavigation,
    git_sessions: crate::git_sessions::Presentation,
    history: crate::git_history::History,
    zoomed: bool,
    details: Option<crate::commit_info::Dialog>,
    changes: Option<working_changes::Pane>,
    details_key: Option<(PathBuf, String)>,
    detail_focus: bool,
    selected_terminal: Option<u64>,
    selected_creation: Option<FolderFilter>,
    pending_git: Option<crate::git_sessions::Selection>,
    detail_tab: usize,
    scrolling: mouse::Offsets,
}

impl MenuState {
    fn save(browser: &Browser, view: &mut View) -> Self {
        let mut dialogs = AreaDialogs::default();
        view.swap_area_dialogs(&mut dialogs);
        Self {
            dialogs,
            tab: view.context(),
            content: view.content_tab(),
            keyboard: std::mem::take(&mut view.workspace_keyboard),
            deep: browser.deep_search,
            archived: browser.include_archived,
            global: view.workspace_global_search,
            selected_folder: view.workspace_folder.clone(),
            folder: browser.folder.clone(),
            focus_root: browser.focus_root.clone(),
            expanded: browser.expanded.clone(),
            initial_folder: browser.initial_folder.clone(),
            groups: browser.subagent_groups.clone(),
            selected: browser.selected.clone(),
            navigation: std::mem::take(&mut view.folder_navigation),
            git_sessions: std::mem::take(view.git_sessions.get_mut()),
            history: std::mem::take(&mut view.history),
            zoomed: view.git_zoomed,
            details: view.git_details.take(),
            changes: view.working_changes.take(),
            details_key: view.git_details_key.take(),
            detail_focus: view.git_details_focused,
            selected_terminal: view.selected_session_terminal.take(),
            selected_creation: view.session_create_folder.take(),
            pending_git: view.transferred_workspace.git_row.take(),
            detail_tab: view.git_details_tab,
            scrolling: std::mem::take(&mut view.mouse_scroll),
        }
    }
    fn restore(mut self, browser: &mut Browser, view: &mut View) {
        browser.deep_search = self.deep;
        browser.include_archived = self.archived;
        browser.folder = self.folder;
        browser.focus_root = self.focus_root;
        browser.initial_folder = self.initial_folder;
        browser.expanded = self.expanded;
        browser.subagent_groups = self.groups;
        browser.selected = self.selected;
        browser.invalidate_views();
        view.folder_rows_snapshot = None;
        view.workspace_global_search = self.global;
        view.workspace_folder = self.selected_folder;
        view.folder_navigation = self.navigation;
        *view.git_sessions.get_mut() = self.git_sessions;
        view.history = self.history;
        view.show_workspace_tab(self.content);
        view.show_workspace_tab(self.tab);
        view.transferred_workspace.git_row = self.pending_git;
        view.workspace_keyboard = self.keyboard;
        view.workspace_keyboard.alt_down = 0;
        view.workspace_keyboard.first_backtick = None;
        view.git_zoomed = self.zoomed;
        view.git_details = self.details;
        view.working_changes = self.changes;
        view.git_details_key = self.details_key;
        view.git_details_focused = self.detail_focus;
        view.selected_session_terminal = self.selected_terminal;
        view.session_create_folder = self.selected_creation;
        view.git_details_tab = self.detail_tab;
        view.mouse_scroll = self.scrolling;
        view.swap_area_dialogs(&mut self.dialogs);
    }
}

pub(super) fn outgoing(
    browser: &Browser,
    view: &View,
    selected: SessionKey,
) -> Option<WorkspaceHandoff> {
    if !view.drawer_open || view.open_sessions.is_some() {
        return None;
    }
    use crate::git_sessions::Selection;
    let git_row = (view.content_tab() == 2)
        .then(|| {
            let rows = view.git_sessions.borrow();
            rows.rows
                .get(rows.selected)
                .and_then(|row| rows.key(row, &view.history))
        })
        .flatten()
        .map(|key| match key {
            Selection::Commit(oid) => WorkspaceGitRow::Commit(oid),
            Selection::Session(key) => WorkspaceGitRow::Session(key),
            Selection::WorkingChanges(path) => {
                WorkspaceGitRow::WorkingChanges(path.as_path().into())
            }
        });
    let row = match view.context() {
        0 if view.folder_navigation.selected_child.is_none() => match &browser.folder {
            FolderFilter::Path(path) => WorkspaceRow::Folder(path.as_path().into()),
            _ => WorkspaceRow::Session,
        },
        2 => match &git_row {
            Some(WorkspaceGitRow::Commit(oid)) => WorkspaceRow::Commit(oid.clone()),
            _ => WorkspaceRow::Session,
        },
        _ => WorkspaceRow::Session,
    };
    Some(WorkspaceHandoff {
        row,
        active_sessions: false,
        tree_over_git: view.context() == 0 && view.content_tab() == 2,
        git_row,
        search_control: Some(view.search_control),
        search_selected: view.search_selected.clone(),
        actions_focused: view.workspace_actions_focused(),
        git_inspection: if view.git_zoomed {
            Some((view.git_details_focused, view.git_details_tab))
        } else {
            view.workspace_keyboard
                .saved_git_focus
                .filter(|(zoom, _, _)| *zoom)
                .map(|(_, focus, tab)| (focus, tab))
        },
        tab: match view.context() {
            0 => WorkspaceTab::Folders,
            2 => WorkspaceTab::Git,
            _ => WorkspaceTab::Sessions,
        },
        selected,
        selected_folder: workspace_folder(browser, view).as_deref().map(OsPath::from),
        global_search: view.workspace_global_search,
        search_query: view.search_query.clone(),
        deep_search: browser.deep_search,
        include_archived: browser.include_archived,
    })
}

pub(super) fn receive(browser: &mut Browser, view: &mut View) -> bool {
    let terminals = view.terminals.get_mut();
    let Some(incoming) = terminals.pending_workspace_handoff() else {
        return false;
    };
    let valid = terminals.active.is_some_and(|id| {
        terminals
            .host_check_navigation_target(&NavigationTarget::new(id, Some(&incoming.selected)))
            .is_ok()
    });
    let state = terminals
        .take_workspace_handoff()
        .expect("pending Workspace handoff");
    if !valid {
        return false;
    }

    view.select_dialog_area(view.drawer_open);
    let cover_preview = view.checkout_preview.needs_poll();
    let was_open = view.drawer_open;
    // An inactive menu can own a confirmation from an earlier visit. Put that
    // form aside too, so it cannot capture the incoming menu’s first keystroke.
    view.select_dialog_area(true);
    let save_menu = was_open || view.workflow_modal().is_some();
    let suspended = Suspended {
        menu: save_menu.then(|| MenuState::save(browser, view)),
        was_open,
        editor: view.binding_editor.take(),
        release: view.session_release.take(),
        discard: view.discard.take(),
        jump: view.session_jump_failure.take(),
        preview_covered: view.transferred_workspace.preview_covered,
    };
    view.transferred_workspace.suspended.push(suspended);
    view.transferred_workspace.preview_covered = cover_preview;
    view.focus_search_results();
    browser.deep_search = state.deep_search;
    browser.include_archived = state.include_archived;
    view.workspace_global_search = state.global_search;
    view.workspace_folder = state.selected_folder.as_ref().map(OsPath::path);
    view.search_query = state.search_query;
    view.search_selected = state
        .search_selected
        .or_else(|| Some(state.selected.clone()));
    view.selected_session_terminal = None;
    if state.tab != WorkspaceTab::Sessions {
        let header = match &state.row {
            WorkspaceRow::Folder(path) => Some(path.path()),
            _ => None,
        };
        if let Some(path) = header
            .clone()
            .or_else(|| browser.session_folder(&state.selected).map(Path::to_owned))
            .or_else(|| view.terminals.borrow().active_folder())
        {
            if browser
                .focus_root
                .as_ref()
                .is_some_and(|root| !path.starts_with(root))
            {
                browser.focus_root = None;
            }
            open_session_folder(browser, &path);
        }
        for parent in browser.conversation_ancestors(&state.selected) {
            browser.subagent_groups.insert(parent, true);
        }
        browser.selected = Some(state.selected.clone());
        view.folder_rows_snapshot = None;
        view.folder_navigation.selected_child = header
            .is_none()
            .then(|| FolderChild::Conversation(state.selected.clone()));
        if state.tab == WorkspaceTab::Git {
            view.transferred_workspace.git_row = Some(match state.row {
                WorkspaceRow::Commit(oid) => crate::git_sessions::Selection::Commit(oid),
                _ => crate::git_sessions::Selection::Session(state.selected),
            });
            view.show_workspace_tab(2);
        } else {
            if state.tree_over_git {
                view.show_workspace_tab(2);
            }
            view.show_workspace_tab(0);
        }
    }
    if let Some(row) = state.git_row {
        use crate::git_sessions::Selection;
        view.transferred_workspace.git_row = Some(match row {
            WorkspaceGitRow::Commit(oid) => Selection::Commit(oid),
            WorkspaceGitRow::Session(key) => Selection::Session(key),
            WorkspaceGitRow::WorkingChanges(path) => Selection::WorkingChanges(path.path()),
        });
    }
    if let Some(control) = state.search_control {
        view.search_control = control;
    }
    if let Some(focus) = view.actions_focus_mut() {
        *focus = state.actions_focused;
    }
    if let Some((focused, tab)) = state.git_inspection {
        if view.context() == 2 {
            view.git_zoomed = true;
            view.git_details_focused = focused;
            view.git_details_tab = tab;
        } else {
            view.workspace_keyboard.saved_git_focus = Some((true, focused, tab));
        }
    }
    true
}

pub(super) fn restore_if_closed(browser: &mut Browser, view: &mut View) {
    if view.drawer_open {
        return;
    }
    let Some(previous) = view.transferred_workspace.suspended.pop() else {
        return;
    };
    view.transferred_workspace.git_row = None;
    view.transferred_workspace.preview_covered = previous.preview_covered;
    if let Some(menu) = previous.menu {
        menu.restore(browser, view);
        if !previous.was_open {
            view.toggle_drawer();
        }
    }
    view.binding_editor = previous.editor;
    view.session_release = previous.release;
    view.discard = previous.discard;
    view.session_jump_failure = previous.jump;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_focus::test_adapter;
    use crossterm::event::KeyCode;

    #[test]
    fn workspace_handoff_retries_and_opens_above_destination_dialog() {
        session_navigation::tests::paired_session(|browser, source, owner, _, id, key| {
            owner
                .register_view(Some(test_adapter::failing_registration()))
                .unwrap();
            source.show_workspace_tab(1);
            source.workspace_global_search = true;
            source.workspace_folder = Some("/different-folder".into());
            browser.include_archived = true;
            browser.deep_search = true;
            source.search_query = "Session".into();
            source.search_selected = Some(key.clone());
            handle_key(browser, source, KeyCode::Enter.into());
            assert!(source.drawer_open);
            assert!(source.session_jump_failure.is_some());
            assert_eq!(source.search_selected.as_ref(), Some(&key));
            owner.wake_display_poll();
            owner.poll();
            assert!(owner.pending_workspace_handoff().is_none());

            owner
                .register_view(Some(test_adapter::ready_registration()))
                .unwrap();
            handle_key(browser, source, KeyCode::Enter.into());
            assert!(source.drawer_open);
            assert_eq!(source.context(), 0);
            assert!(source.session_jump_failure.is_none());
            assert_eq!(source.terminals.borrow().active, None);
            let mut dest = View::default();
            *dest.terminals.get_mut() = std::mem::take(owner);
            let mut catalog = super::super::cleanup_tests::entry_fixture(2, 1);
            catalog.remove_session(&key);
            dest.show_workspace_tab(0);
            dest.workspace_folder = Some("/original".into());
            dest.error_dialog = Some(crate::error_dialog::ErrorDialog::new(
                "Original confirmation",
                "Existing workflow",
                String::new(),
            ));
            dest.terminals.get_mut().wake_display_poll();
            dest.terminals.get_mut().poll();
            assert!(receive(&mut catalog, &mut dest));
            assert_eq!(dest.context(), 1);
            assert!(
                dest.workspace_global_search && catalog.include_archived && catalog.deep_search
            );
            assert_eq!(
                dest.workspace_folder.as_deref(),
                Some(Path::new("/different-folder"))
            );
            assert_eq!(dest.search_query, "Session");
            assert_eq!(dest.search_selected.as_ref(), Some(&key));
            assert_eq!(search_rows(&catalog, &dest).len(), 1);
            assert!(selected_saved_row(&catalog, &dest).is_none());
            assert_eq!(selected_saved_row(browser, &dest).unwrap().key, key);
            assert!(dest.workflow_modal().is_none());
            assert_eq!(dest.terminals.borrow().active, Some(id));
            handle_key(&mut catalog, &mut dest, KeyCode::Esc.into());
            assert!(dest.drawer_open);
            assert_eq!(dest.context(), 0);
            assert_eq!(
                dest.workspace_folder.as_deref(),
                Some(Path::new("/original"))
            );
            assert!(matches!(dest.workflow_modal(), Some(Modal::Error(_))));
            assert!(!catalog.deep_search && !dest.workspace_global_search);
            *owner = std::mem::take(dest.terminals.get_mut());
        });
    }

    #[test]
    fn activating_a_folder_with_one_session_transfers_the_folder_header() {
        session_navigation::tests::paired_session(|browser, source, owner, _, _, _| {
            owner
                .register_view(Some(test_adapter::ready_registration()))
                .unwrap();
            source.show_workspace_tab(2);
            source.show_workspace_tab(0);
            handle_key(browser, source, KeyCode::Enter.into());
            assert!(source.drawer_open);
            assert_eq!(source.context(), 0);
            let mut dest = View::default();
            *dest.terminals.get_mut() = std::mem::take(owner);
            let mut catalog = super::super::cleanup_tests::entry_fixture(1, 1);
            dest.error_dialog = Some(crate::error_dialog::ErrorDialog::new(
                "Destination",
                "Pending confirmation",
                String::new(),
            ));
            dest.terminals.get_mut().wake_display_poll();
            dest.terminals.get_mut().poll();
            assert!(receive(&mut catalog, &mut dest));
            assert_eq!(dest.context(), 0);
            assert!(dest.folder_navigation.selected_child.is_none());
            assert_eq!(catalog.folder, browser.folder);
            assert!(dest.workflow_modal().is_none());
            handle_key(&mut catalog, &mut dest, KeyCode::Esc.into());
            assert!(dest.drawer_open);
            assert_eq!(dest.context(), 2);
            handle_key(&mut catalog, &mut dest, KeyCode::Esc.into());
            assert!(!dest.drawer_open);
            assert!(matches!(dest.workflow_modal(), Some(Modal::Error(_))));
            *owner = std::mem::take(dest.terminals.get_mut());
        });
    }

    #[test]
    fn standalone_picker_inside_workspace_does_not_transfer_the_menu() {
        session_navigation::tests::paired_session(|browser, source, owner, _, _, key| {
            owner
                .register_view(Some(test_adapter::ready_registration()))
                .unwrap();
            source.show_workspace_tab(0);
            source.open_sessions = Some(OpenSessionPicker {
                selected: Some(key),
                ..Default::default()
            });
            handle_key(browser, source, KeyCode::Enter.into());
            assert!(source.drawer_open);
            assert!(source.session_jump_failure.is_none());
            owner.wake_display_poll();
            owner.poll();
            assert!(owner.pending_workspace_handoff().is_none());
        });
    }
}
