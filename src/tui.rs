use crate::activity_animation::{ActivityAnimation, IDLE_COLOR, WAITING_COLOR};
use crate::browser::{Browser, Discovery, FolderFilter, FolderRow, safe_text};
use crate::inline_terminal::SessionLocation;
use crate::scrollbar;
use crate::terminal_host::DisplayNotice;
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Clear, HighlightSpacing, List, ListItem, ListState, Padding,
        Paragraph, Wrap,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const TERMINAL_UPDATE_WARNING: &str =
    "Terminal updates degraded · Reopen Tracr to restore notifications";

mod activity;
mod finished;
mod open_highlight;
mod session_history;
mod stop_rows;
use crate::session_release_ui::StopStatus;
pub(crate) mod bindings;
pub(crate) mod mouse;
mod project_filter;
mod project_transcripts;
mod session_navigation;
mod session_recovery;
mod window_title;
pub(crate) mod working_changes;
mod workspace_keyboard;
mod workspace_modes;
mod workspace_transfer;

pub struct CreationDestination {
    input: String,
    picker: crate::path_picker::Picker,
}

pub struct RelinkModal {
    pub standalone: Option<crate::providers::codex_standalone::move_client::Review>,
    pub session: crate::domain::SessionSummary,
    pub input: String,
    pub picker: Option<crate::path_picker::Picker>,
    pub preview: Option<crate::relocation::Preview>,
    pub family: Option<crate::family_relink::Plan>,
    pub recovery: bool,
    pub busy: bool,
    pub executing: bool,
    pub error: Option<String>,
    pub fork: bool,
}
impl RelinkModal {
    fn can_go_back(&self) -> bool {
        self.reviewing() && self.picker.is_some() && !self.recovery && !self.fork
    }

    fn destination(&self) -> PathBuf {
        if let Some(plan) = &self.family {
            return plan.destination().to_owned();
        }
        if let Some(preview) = &self.preview {
            return preview.target.clone();
        }
        self.picker
            .as_ref()
            .and_then(|picker| picker.session_target(&self.input))
            .unwrap_or_else(|| PathBuf::from(&self.input))
    }

    fn reviewing(&self) -> bool {
        self.standalone.is_some()
            || self.family.is_some()
            || self.preview.is_some()
            || (self.fork && self.picker.is_none())
    }
}
pub fn relink_error(
    session: &str,
    old: &str,
    target: &str,
    failure: &crate::relocation::Failure,
    needs_recovery: bool,
) -> crate::error_dialog::ErrorDialog {
    let title = if needs_recovery {
        "Relink needs recovery"
    } else {
        "Couldn't relink session"
    };
    let explanation = if failure.kind == crate::relocation::FailureKind::PermissionProfile {
        "This session uses a permission profile that tracr does not yet support for relinking. Permission profiles control what a session can access."
    } else {
        &failure.detail
    };
    let outcome = if needs_recovery {
        "The folder may already have changed. Close this dialog and choose Inspect/recover relocation from Actions."
    } else if failure.kind == crate::relocation::FailureKind::PermissionProfile {
        "Its folder was not changed. Your session remains available, but tracr cannot move it with its current permission settings."
    } else {
        "tracr did not change the session's folder during this attempt."
    };
    crate::error_dialog::ErrorDialog::new(
        title,
        "! Relink failed",
        format!(
            "{explanation}\n\n{outcome}\n\nSession: {session}\nOriginal folder: {old}\nRequested destination: {target}\n\nTechnical details: {}",
            failure.detail
        ),
    )
}
fn show_relink_failure(view: &mut View, failure: crate::relocation::Failure, needs_recovery: bool) {
    view.terminal_recovery = None;
    if !needs_recovery {
        if let Some(modal) = view
            .relink
            .as_mut()
            .filter(|modal| !modal.recovery && modal.preview.is_some())
        {
            let old = modal
                .session
                .cwd
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let dialog = if failure.kind == crate::relocation::FailureKind::StillLoaded {
                Some(crate::terminal_recovery::Dialog::still_loaded(
                    &modal.session.title,
                    &old,
                    &modal.input,
                ))
            } else {
                failure.terminals.clone().map(|blocker| {
                    crate::terminal_recovery::Dialog::new(
                        blocker,
                        &modal.session.title,
                        &old,
                        &modal.input,
                    )
                })
            };
            if let Some(dialog) = dialog {
                modal.busy = false;
                modal.executing = false;
                view.terminal_recovery = Some(dialog);
                return;
            }
        }
    }

    if let Some(modal) = view.relink.take() {
        view.error_dialog = Some(relink_error(
            &modal.session.title,
            &modal
                .session
                .cwd
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            &modal.destination().display().to_string(),
            &failure,
            needs_recovery,
        ));
    }
}
fn show_folder_failure(view: &mut View, message: String, recovery: bool) {
    if let Some(modal) = view.folder_move.take() {
        let target = modal
            .plan
            .as_ref()
            .map(|p| p.target.clone())
            .unwrap_or_else(|| {
                modal
                    .target()
                    .unwrap_or_else(|_| std::path::PathBuf::from(&modal.input))
            });
        let count = modal
            .plan
            .as_ref()
            .map(|p| p.entries.len().to_string())
            .unwrap_or_else(|| "Not yet determined".into());
        let title = if recovery {
            "Move needs recovery"
        } else {
            "Folder was not moved"
        };
        let outcome = if recovery {
            "Files may already be at the destination. Close this dialog and choose Inspect/recover relocation from Actions to finish the move."
        } else {
            "tracr did not move the folder during this attempt."
        };
        view.error_dialog = Some(crate::error_dialog::ErrorDialog::new(
            title,
            "! Folder move failed",
            format!(
                "{outcome}\n\nOriginal folder: {}\nRequested destination: {}\nAffected sessions: {count}\n\nTechnical details:\n{message}",
                modal.old.display(),
                target.display()
            ),
        ));
    }
}
pub struct WorktreePicker {
    offset: std::cell::Cell<usize>,
    repository: std::path::PathBuf,
    purpose: WorktreePurpose,
    matches: Vec<crate::git::Worktree>,
    selected: usize,
    page_size: std::cell::Cell<usize>,
}

enum WorktreePurpose {
    Commit(String),
    ProjectSession(String),
    ContinueTranscript(Box<crate::project_transcripts::Record>),
}

fn matching_worktrees(
    browser: &Browser,
    repository: &std::path::Path,
    oid: &str,
) -> Result<Vec<crate::git::Worktree>, String> {
    if browser.repository_errors.contains_key(repository) {
        return Err("Worktree information is stale or refreshing. Try again after refresh.".into());
    }
    let repo = browser
        .repositories
        .get(repository)
        .ok_or("Worktree information is unavailable. Refresh and try again.")?;
    let mut matches: Vec<_> = repo
        .worktrees
        .iter()
        .filter(|w| !w.bare && w.head.as_deref() == Some(oid))
        .cloned()
        .collect();
    matches.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(matches)
}

fn select_git_worktree(browser: &mut Browser, view: &mut View, picker: &WorktreePicker) -> Action {
    let Some(target) = picker.matches.get(picker.selected) else {
        return Action::Continue;
    };
    let WorktreePurpose::Commit(oid) = &picker.purpose else {
        if browser.repository_errors.contains_key(&picker.repository)
            || !browser
                .repositories
                .get(&picker.repository)
                .is_some_and(|repo| {
                    repo.worktrees
                        .iter()
                        .any(|w| !w.bare && !w.prunable && w.path == target.path)
                })
            || !target.path.is_dir()
        {
            view.message = Some("Worktree changed or was removed. Open the project again.".into());
            return Action::Continue;
        }
        if creation_sources(browser).is_empty() {
            view.message = Some("No Codex source is available to start a session.".into());
            return Action::Continue;
        }
        let action = choose_new_session(browser, view, target.path.clone(), false);
        if let WorktreePurpose::ContinueTranscript(record) = &picker.purpose {
            view.transcript_dialogs.continuation = Some(record.as_ref().clone());
        }
        return action;
    };
    match matching_worktrees(browser, &picker.repository, oid) {
        Ok(matches) if matches.iter().any(|w| w.path == target.path) => {
            return enter_folder_at(browser, view, &target.path);
        }
        Ok(_) => {
            view.message = Some("Worktree changed or was removed. Select the commit again.".into())
        }
        Err(message) => view.message = Some(message),
    }
    Action::Continue
}

#[derive(Default)]
pub struct FolderNavigation {
    deadline: Option<std::time::Instant>,
    key: Option<KeyCode>,
    selected_child: Option<FolderChild>,
    // The Sessions folder may be deeper than the displayed parent in Projects.
    return_from_sessions: Option<(PathBuf, PathBuf)>,
}
impl FolderNavigation {
    fn observe(&mut self, key: KeyEvent, folder_focused: bool, now: std::time::Instant) {
        let navigation = key.modifiers == KeyModifiers::NONE
            && matches!(
                key.code,
                KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k')
            );
        if folder_focused && navigation && key.kind != KeyEventKind::Release {
            self.key = Some(key.code);
            self.deadline = Some(now + Duration::from_millis(75));
        } else if self.deadline.is_some()
            && (key.kind != KeyEventKind::Release || self.key == Some(key.code))
        {
            self.deadline = Some(now);
        }
    }

    fn pending(&self) -> bool {
        self.deadline.is_some()
    }

    fn ready(&self, now: std::time::Instant, input_waiting: bool) -> bool {
        self.deadline.is_some_and(|deadline| now >= deadline) && !input_waiting
    }

    fn finish(&mut self) {
        self.deadline = None;
        self.key = None;
    }
}

#[derive(Default)]
pub struct TranscriptDialogs {
    picker: Option<project_transcripts::Picker>,
    continuation: Option<crate::project_transcripts::Record>,
}

/// Dialogs, drafts, and feedback preserved for the inactive application area.
#[derive(Default)]
pub struct AreaDialogs {
    open_sessions: Option<OpenSessionPicker>,
    session_recovery: Option<session_recovery::Picker>,
    pub terminal_recovery: Option<crate::terminal_recovery::Dialog>,
    pub editing: bool,
    pub search_query: String,
    pub search_selected: Option<crate::domain::SessionKey>,
    pub help: bool,
    pub help_selected: usize,
    pub help_entries: Option<Vec<MenuEntry>>,
    pub help_control: usize,
    pub help_query: String,
    pub search_control: usize,
    pub source_control: usize,
    pub relink_back: bool,
    pub relink_scroll: u16,
    pub relink_scroll_limit: std::cell::Cell<u16>,
    pub info: Option<InfoModal>,
    pub commit_info: Option<crate::commit_info::Dialog>,
    pub working_changes_dialog: Option<working_changes::Dialog>,
    pub message: Option<String>,
    pub stop_notice: Option<(String, Option<std::time::Instant>)>,
    pub preparing: bool,
    pub pending_worktree_target: Option<(PathBuf, Option<String>)>,
    pub source_picker: Option<usize>,
    pub creation_folder: Option<std::path::PathBuf>,
    pub automatic_creation: bool,
    pub new_session_dialog: bool,
    pub creation_destination: Option<CreationDestination>,
    pub worktree_picker: Option<WorktreePicker>,
    pub transcript_dialogs: TranscriptDialogs,
    pub relink: Option<RelinkModal>,
    pub folder_move: Option<crate::folder_move_ui::Modal>,
    pub worktree_create: Option<crate::worktree_create_ui::Modal>,
    pub error_dialog: Option<crate::error_dialog::ErrorDialog>,
}

#[derive(Clone, Copy, Default)]
pub struct DrawerReminder {
    learned: bool,
    started: bool,
    deadline: Option<std::time::Instant>,
}
impl DrawerReminder {
    fn expire(&mut self, now: std::time::Instant) {
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            self.deadline = None;
        }
    }
    fn visible(&mut self, now: std::time::Instant, eligible: bool) -> bool {
        if self.learned || !eligible {
            return false;
        }
        if !self.started {
            self.started = true;
            self.deadline = Some(now + Duration::from_secs(2));
        }
        self.deadline.is_some_and(|deadline| now < deadline)
    }
    fn learn(&mut self) {
        self.learned = true;
        self.deadline = None;
    }
}

/// Geometry of a list with variable-height entries from its last draw.
#[derive(Default)]
pub struct ListPage {
    height: usize,
    starts: Vec<usize>,
}

impl ListPage {
    fn clear(&mut self) {
        self.height = 0;
        self.starts.clear();
    }

    pub(crate) fn set(&mut self, height: usize, starts: Vec<usize>) {
        *self = Self { height, starts };
    }

    pub(crate) fn select(&self, code: KeyCode, index: usize, len: usize) -> usize {
        if self.starts.len() != len || len == 0 || self.height == 0 {
            return list_index(code, index, len, 1);
        }
        let index = index.min(len - 1);
        match code {
            KeyCode::PageUp => {
                let target = self.starts[index].saturating_sub(self.height);
                self.starts
                    .partition_point(|&start| start <= target)
                    .saturating_sub(1)
                    .min(index.saturating_sub(1))
            }
            KeyCode::PageDown => {
                let target = self.starts[index].saturating_add(self.height);
                self.starts
                    .partition_point(|&start| start < target)
                    .min(len - 1)
            }
            _ => list_index(code, index, len, 1),
        }
    }

    pub(crate) fn set_items(&mut self, height: usize, items: &[ListItem<'_>]) {
        let mut start = 0;
        self.set(
            height,
            items
                .iter()
                .map(|item| {
                    let offset = start;
                    start += item.height();
                    offset
                })
                .collect(),
        );
    }
}

pub(crate) fn list_index(code: KeyCode, index: usize, len: usize, page: usize) -> usize {
    let last = len.saturating_sub(1);
    let index = index.min(last);
    match code {
        KeyCode::Home => 0,
        KeyCode::End => last,
        KeyCode::Up => index.saturating_sub(1),
        KeyCode::Down => index.saturating_add(1).min(last),
        KeyCode::PageUp => index.saturating_sub(page.max(1)),
        KeyCode::PageDown => index.saturating_add(page.max(1)).min(last),
        _ => index,
    }
}

#[doc(hidden)]
pub enum FolderPaneRow {
    Folder(FolderRow),
    OpenTerminals {
        folder: PathBuf,
        depth: usize,
    },
    Conversation {
        key: crate::domain::SessionKey,
        group: FolderFilter,
        title: String,
        status: crate::domain::RuntimeStatus,
        depth: usize,
        family: crate::subagents::Group,
    },
}

impl FolderPaneRow {
    fn workspace_cursor_target(&self, browser: &Browser) -> bool {
        matches!(self, Self::Folder(FolderRow { filter: FolderFilter::Path(path), checkout, .. })
            if !checkout.as_ref().is_some_and(|checkout| checkout.linked)
            && !matches!(browser.folders.get(path), Some(crate::domain::FolderStatus::Unlinked
                | crate::domain::FolderStatus::Inaccessible { .. })))
    }

    fn depth(&self) -> usize {
        match self {
            Self::Folder(row) => row.depth,
            Self::OpenTerminals { depth, .. } | Self::Conversation { depth, .. } => *depth,
        }
    }
    #[cfg(test)]
    fn text(&self) -> String {
        match self {
            Self::OpenTerminals { .. } => "Open terminals…".into(),
            Self::Folder(row) => safe_text(&row.label),
            Self::Conversation { title, status, .. } => {
                format!("{} · {title}", open_session_label(*status))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FolderChild {
    Conversation(crate::domain::SessionKey),
    OpenTerminals(PathBuf),
}

impl FolderChild {
    fn key(&self) -> Option<&crate::domain::SessionKey> {
        match self {
            Self::Conversation(key) => Some(key),
            Self::OpenTerminals(_) => None,
        }
    }
}

struct SessionTerminalRow {
    folder: PathBuf,
    key: Option<crate::domain::SessionKey>,
    id: u64,
    title: String,
    location: SessionLocation,
    status: Span<'static>,
}

struct SessionRows {
    listed: std::sync::Arc<Vec<crate::domain::SessionSummary>>,
    visible: Vec<crate::domain::SessionSummary>,
    families: Vec<crate::subagents::Row>,
}

impl SessionRows {
    fn new(browser: &Browser, listed: std::sync::Arc<Vec<crate::domain::SessionSummary>>) -> Self {
        let (visible, families) = session_tree(browser, listed.as_ref().clone());
        Self {
            listed,
            visible,
            families,
        }
    }
}

type SubagentExpansion = BTreeMap<crate::domain::SessionKey, bool>;
type SessionRowsCache = (
    std::sync::Arc<Vec<crate::domain::SessionSummary>>,
    SubagentExpansion,
    std::rc::Rc<SessionRows>,
);

#[doc(hidden)]
#[derive(Default)]
pub struct BrowserRowsCache {
    workspace: std::cell::RefCell<Option<WorkspaceRows>>,
    folders: std::cell::RefCell<Option<FolderPaneCache>>,
    sessions: std::cell::RefCell<Option<SessionRowsCache>>,
}

struct FolderPaneCache {
    revision: u64,
    scope: crate::browser::FolderScope,
    groups: SubagentExpansion,
    unresolved: BTreeSet<PathBuf>,
    rows: std::rc::Rc<Vec<FolderPaneRow>>,
}

fn session_tree(
    browser: &Browser,
    sessions: Vec<crate::domain::SessionSummary>,
) -> (
    Vec<crate::domain::SessionSummary>,
    Vec<crate::subagents::Row>,
) {
    let rows = crate::subagents::layout(
        &sessions,
        |session| (session, browser.conversation_root(session)),
        &browser.subagent_groups,
    );
    (order_sessions(sessions, &rows), rows)
}

fn order_sessions(
    sessions: Vec<crate::domain::SessionSummary>,
    rows: &[crate::subagents::Row],
) -> Vec<crate::domain::SessionSummary> {
    let mut sessions: Vec<_> = sessions.into_iter().map(Some).collect();
    rows.iter()
        .map(|row| sessions[row.index].take().expect("unique session row"))
        .collect()
}

fn session_terminal_rows(
    browser: &Browser,
    view: &View,
    sessions: &[crate::domain::SessionSummary],
) -> Vec<SessionTerminalRow> {
    let FolderFilter::Path(folder) = &browser.folder else {
        return Vec::new();
    };
    if !browser.query.trim().is_empty() {
        return Vec::new();
    }
    let terminals = view.terminals.borrow();
    terminals
        .open_terminals()
        .filter(|terminal| {
            browser.folder_matches_path(folder, &terminal.folder)
                && !sessions
                    .iter()
                    .any(|session| terminals.conversation_key(terminal) == Some(&session.key))
        })
        .map(|terminal| SessionTerminalRow {
            folder: terminal.folder.clone(),
            id: terminal.id,
            key: terminals.conversation_key(terminal).cloned(),
            title: terminals.display_title(terminal, browser),
            location: terminals.terminal_location(terminal.id),
            status: terminals.display_status(terminal, browser, &view.activity_animation),
        })
        .collect()
}

fn session_choice_index(
    browser: &Browser,
    view: &View,
    sessions: &[crate::domain::SessionSummary],
    terminals: &[SessionTerminalRow],
) -> Option<usize> {
    terminals
        .iter()
        .position(|terminal| Some(terminal.id) == view.selected_session_terminal)
        .map(|index| sessions.len() + index)
        .or_else(|| {
            sessions
                .iter()
                .position(|session| Some(&session.key) == browser.selected.as_ref())
        })
        .or_else(|| (sessions.is_empty() && !terminals.is_empty()).then_some(0))
}

fn select_session_choice(
    browser: &mut Browser,
    view: &mut View,
    position: impl FnOnce(usize, usize) -> usize,
) {
    let rows = view.session_rows(browser);
    let terminals = session_terminal_rows(browser, view, &rows.listed);
    let sessions = &rows.visible;
    let count = sessions.len() + terminals.len();
    if count == 0 {
        view.session_create_folder = None;
        return;
    }
    let create_rows = usize::from(can_create(browser));
    let current = if view.session_create_selected(browser) {
        count
    } else {
        session_choice_index(browser, view, sessions, &terminals).unwrap_or(0)
    };
    let index = position(current, count + create_rows - 1);
    if index == count {
        view.session_create_folder = Some(browser.folder.clone());
        return;
    }
    view.session_create_folder = None;
    if let Some(session) = sessions.get(index) {
        browser.selected = Some(session.key.clone());
        view.selected_session_terminal = None;
    } else {
        view.selected_session_terminal = terminals
            .get(index.saturating_sub(sessions.len()))
            .map(|terminal| terminal.id);
    }
}

pub struct View {
    #[doc(hidden)]
    pub bindings: bindings::Bindings,
    #[doc(hidden)]
    pub binding_editor: Option<bindings::Editor>,
    #[doc(hidden)]
    pub actions_hit: std::cell::Cell<Rect>,
    #[doc(hidden)]
    pub open_sessions: Option<OpenSessionPicker>,
    #[doc(hidden)]
    pub session_recovery: Option<session_recovery::Picker>,
    pub folder_navigation: FolderNavigation,
    pub project_filter: project_filter::Filter,
    /// Scoped to the displayed frame and its next input; cleared before updates.
    #[doc(hidden)]
    pub folder_rows_snapshot: Option<std::rc::Rc<Vec<FolderPaneRow>>>,
    #[doc(hidden)]
    pub browser_rows: BrowserRowsCache,
    #[doc(hidden)]
    pub selected_session_terminal: Option<u64>,
    #[doc(hidden)]
    pub session_create_folder: Option<FolderFilter>,
    pub drawer_reminder: std::cell::Cell<DrawerReminder>,
    // Keyboard focus / explicit opening; wide session browsing also pins visibility.
    pub drawer_open: bool,
    pub workspace_sessions: bool,
    #[doc(hidden)]
    pub transferred_workspace: workspace_transfer::Layers,
    pub drawer_git: bool,
    pub tree_over_git: bool,
    /// Area whose dialog fields are currently loaded: false = main, true = drawer.
    /// Background completion polling can temporarily select the hidden area.
    pub dialog_area: bool,
    pub hidden_dialogs: AreaDialogs,
    #[doc(hidden)]
    pub workspace_keyboard: workspace_keyboard::State,
    pub layout_mode: std::cell::Cell<LayoutMode>,
    pub terminals: std::cell::RefCell<crate::inline_terminal::Manager>,
    #[doc(hidden)]
    pub session_jump_failure: Option<session_navigation::JumpFailure>,
    #[doc(hidden)]
    pub resume_selection: Option<crate::domain::SessionKey>,
    #[doc(hidden)]
    pub relink_selection: Option<crate::domain::SessionKey>,
    #[doc(hidden)]
    pub terminal_updates_degraded: bool,
    #[doc(hidden)]
    pub activity_animation: ActivityAnimation,
    #[doc(hidden)]
    pub open_highlight: open_highlight::Highlight,
    #[doc(hidden)]
    pub terminal_background: Option<[u8; 3]>,
    pub session_preview: std::cell::RefCell<crate::session_preview::Controller>,
    #[doc(hidden)]
    pub checkout_preview: crate::checkout_preview::Controller,
    pub terminal_recovery: Option<crate::terminal_recovery::Dialog>,
    pub history: crate::git_history::History,
    pub git_sessions: std::cell::RefCell<crate::git_sessions::Presentation>,
    #[doc(hidden)]
    pub git_branch_copy_request: Option<String>,
    pub git_preview: std::cell::RefCell<Option<(FolderFilter, ratatui::buffer::Buffer)>>,
    pub git_navigation_loading: bool,
    pub git_navigation_error: bool,
    pub git_hidden: bool,
    pub git_details_visible: bool,
    pub git_details: Option<crate::commit_info::Dialog>,
    pub working_changes: Option<working_changes::Pane>,
    pub git_details_key: Option<(std::path::PathBuf, String)>,
    pub git_details_focused: bool,
    pub git_details_tab: usize,
    pub folders_hidden: bool,
    pub git_size_limited: bool,
    pub git_watch_error: Option<String>,
    pub git_focus: bool,
    pub focus: usize,
    pub editing: bool,
    pub search_query: String,
    pub workspace_startup_folder: Option<PathBuf>,
    #[doc(hidden)]
    pub workspace: workspace_modes::State,
    pub pending_worktree_target: Option<(PathBuf, Option<String>)>,
    pub search_selected: Option<crate::domain::SessionKey>,
    pub search_repositories: std::cell::RefCell<BTreeSet<PathBuf>>,
    pub search_age_deadline: std::cell::Cell<Option<std::time::Instant>>,
    pub help: bool,
    pub help_selected: usize,
    pub help_entries: Option<Vec<MenuEntry>>,
    pub help_control: usize,
    pub help_query: String,
    pub search_control: usize,
    pub source_control: usize,
    pub relink_back: bool,
    pub relink_scroll: u16,
    pub relink_scroll_limit: std::cell::Cell<u16>,
    pub folder_top: std::cell::Cell<usize>,
    pub details_split: mouse::DetailsSplit,
    pub mouse_scroll: mouse::Offsets,
    pub mouse_folder_top: Option<usize>,
    pub folder_page_size: std::cell::Cell<usize>,
    pub session_offset: std::cell::Cell<usize>,
    pub session_page_size: std::cell::Cell<usize>,
    #[doc(hidden)]
    pub session_rows_drawn: std::cell::Cell<bool>,
    pub source_offset: std::cell::Cell<usize>,
    pub source_page_size: std::cell::Cell<usize>,
    pub help_page: std::cell::RefCell<ListPage>,
    pub search_offset: std::cell::Cell<usize>,
    pub search_page: std::cell::RefCell<ListPage>,
    pub info: Option<InfoModal>,
    pub commit_info: Option<crate::commit_info::Dialog>,
    pub working_changes_dialog: Option<working_changes::Dialog>,
    pub message: Option<String>,
    pub stop_notice: Option<(String, Option<std::time::Instant>)>,
    pub preparing: bool,
    pub source_picker: Option<usize>,
    pub creation_folder: Option<std::path::PathBuf>,
    #[doc(hidden)]
    pub automatic_creation: bool,
    pub new_session_dialog: bool,
    pub creation_destination: Option<CreationDestination>,
    pub worktree_picker: Option<WorktreePicker>,
    pub transcript_dialogs: TranscriptDialogs,
    #[doc(hidden)]
    pub transcript_drafts: project_transcripts::Drafts,
    pub relink: Option<RelinkModal>,
    pub folder_move: Option<crate::folder_move_ui::Modal>,
    pub worktree_create: Option<crate::worktree_create_ui::Modal>,
    #[doc(hidden)]
    pub discard: Option<crate::worktree_discard_ui::Modal>,
    #[doc(hidden)]
    pub session_release: Option<crate::session_release_ui::Modal>,
    #[doc(hidden)]
    pub stop_rows: stop_rows::StopRows,
    pub single_stop: Option<(bool, crate::session_release_ui::SingleStop)>,
    #[doc(hidden)]
    pub swapped_session_release: Option<crate::session_release_ui::Modal>,
    #[doc(hidden)]
    pub discard_recovery_root: Option<std::path::PathBuf>,
    pub recovery_index: usize,
    pub recovery_available: bool,
    pub error_dialog: Option<crate::error_dialog::ErrorDialog>,
}
impl Default for View {
    fn default() -> Self {
        Self {
            bindings: Default::default(),
            binding_editor: None,
            actions_hit: Default::default(),
            open_sessions: None,
            session_recovery: None,
            folder_navigation: Default::default(),
            project_filter: Default::default(),
            checkout_preview: Default::default(),
            folder_rows_snapshot: Default::default(),
            browser_rows: Default::default(),
            selected_session_terminal: None,
            session_create_folder: None,
            drawer_reminder: Default::default(),
            drawer_open: Default::default(),
            workspace_sessions: false,
            transferred_workspace: Default::default(),
            drawer_git: Default::default(),
            tree_over_git: false,
            dialog_area: Default::default(),
            hidden_dialogs: Default::default(),
            workspace_keyboard: Default::default(),
            layout_mode: Default::default(),
            terminals: Default::default(),
            session_jump_failure: None,
            resume_selection: None,
            relink_selection: None,
            terminal_updates_degraded: false,
            activity_animation: Default::default(),
            open_highlight: Default::default(),
            terminal_background: None,
            session_preview: Default::default(),
            terminal_recovery: Default::default(),
            history: Default::default(),
            git_sessions: Default::default(),
            git_branch_copy_request: None,
            git_preview: Default::default(),
            git_navigation_loading: false,
            git_navigation_error: false,
            git_hidden: Default::default(),
            git_details_visible: false,
            git_details: None,
            working_changes: None,
            git_details_key: None,
            git_details_focused: false,
            git_details_tab: 0,
            folders_hidden: Default::default(),
            git_size_limited: Default::default(),
            git_watch_error: Default::default(),
            git_focus: Default::default(),
            focus: 1,
            editing: Default::default(),
            search_query: Default::default(),
            workspace_startup_folder: None,
            workspace: Default::default(),
            pending_worktree_target: None,
            search_selected: Default::default(),
            search_repositories: Default::default(),
            search_age_deadline: Default::default(),
            help: Default::default(),
            help_selected: Default::default(),
            help_entries: Default::default(),
            help_control: Default::default(),
            help_query: Default::default(),
            search_control: Default::default(),
            source_control: Default::default(),
            relink_back: Default::default(),
            relink_scroll: Default::default(),
            relink_scroll_limit: Default::default(),
            folder_top: Default::default(),
            details_split: Default::default(),
            mouse_scroll: Default::default(),
            mouse_folder_top: None,
            folder_page_size: Default::default(),
            session_offset: Default::default(),
            session_page_size: Default::default(),
            session_rows_drawn: Default::default(),
            source_offset: Default::default(),
            source_page_size: Default::default(),
            help_page: Default::default(),
            search_offset: Default::default(),
            search_page: Default::default(),
            info: Default::default(),
            commit_info: Default::default(),
            working_changes_dialog: Default::default(),
            message: Default::default(),
            preparing: Default::default(),
            source_picker: Default::default(),
            creation_folder: Default::default(),
            automatic_creation: false,
            new_session_dialog: false,
            creation_destination: None,
            worktree_picker: Default::default(),
            transcript_dialogs: Default::default(),
            transcript_drafts: Default::default(),
            relink: Default::default(),
            folder_move: Default::default(),
            worktree_create: Default::default(),
            discard: None,
            session_release: None,
            swapped_session_release: None,
            single_stop: None,
            stop_rows: Default::default(),
            stop_notice: None,
            discard_recovery_root: None,
            recovery_index: Default::default(),
            recovery_available: Default::default(),
            error_dialog: Default::default(),
        }
    }
}

const RELINK_SUCCESS: &str = "Session relinked and verified.";

impl View {
    fn report_relinked(
        &mut self,
        key: &crate::domain::SessionKey,
        destination: &std::path::Path,
        processes: crate::move_processes::Report,
    ) {
        let mut message = format!("{RELINK_SUCCESS} Destination: {}", destination.display());
        if processes.needs_dialog {
            self.error_dialog = Some(crate::error_dialog::ErrorDialog::information(
                "Session moved · process report",
                processes.text,
            ));
        } else if !processes.text.is_empty() {
            message.push_str(" · ");
            message.push_str(&processes.text);
        }
        if let Some(picker) = &mut self.session_recovery {
            picker.relinked(key, message.clone());
        }
        self.message = Some(message);
    }

    fn session_rows(&self, browser: &Browser) -> std::rc::Rc<SessionRows> {
        let listed = browser.visible_rows();
        if let Some((key, groups, rows)) = &*self.browser_rows.sessions.borrow()
            && std::sync::Arc::ptr_eq(key, &listed)
            && groups == &browser.subagent_groups
        {
            return rows.clone();
        }
        let rows = std::rc::Rc::new(SessionRows::new(browser, listed.clone()));
        if browser.view_cache_enabled() {
            *self.browser_rows.sessions.borrow_mut() =
                Some((listed, browser.subagent_groups.clone(), rows.clone()));
        }
        rows
    }

    fn conversation_folder<'a>(
        browser: &'a Browser,
        session: &'a crate::domain::SessionSummary,
    ) -> Option<&'a PathBuf> {
        crate::git_sessions::conversation_checkout(browser, session)
            .map(|(_, root)| root)
            .or(session.cwd.as_ref())
    }

    fn jump_session_folder(&mut self, browser: &mut Browser, forward: bool) {
        let folders: BTreeSet<_> = browser
            .open_sessions()
            .iter()
            .filter_map(|(session, _)| Self::conversation_folder(browser, session).cloned())
            .collect();
        let rows = self.folder_rows(browser);
        let Some(current) = rows
            .iter()
            .position(|row| matches!(row, FolderPaneRow::Folder(f) if f.filter == browser.folder))
        else {
            return;
        };
        let eligible = |row: &&FolderPaneRow| {
            (!self.chooser_open() || row.workspace_cursor_target(browser))
                && matches!(row, FolderPaneRow::Folder(f) if matches!(&f.filter, FolderFilter::Path(path) if folders.contains(path)))
        };
        let destination = if forward {
            rows[current + 1..].iter().find(eligible)
        } else {
            rows[..current].iter().rev().find(eligible)
        };
        if let Some(row) = destination {
            self.select_folder_row(browser, row);
        }
    }

    fn folder_rows(&self, browser: &Browser) -> std::rc::Rc<Vec<FolderPaneRow>> {
        if let Some(rows) = &self.folder_rows_snapshot {
            return rows.clone();
        }
        let unresolved: BTreeSet<_> = self
            .terminals
            .borrow()
            .unidentified_codex_terminals(browser)
            .map(|terminal| terminal.folder.clone())
            .collect();
        let scope = browser.folder_scope();
        if self.stop_rows.is_empty()
            && let Some(cached) = &*self.browser_rows.folders.borrow()
            && cached.revision == browser.view_revision
            && cached.scope == scope
            && cached.groups == browser.subagent_groups
            && cached.unresolved == unresolved
        {
            return cached.rows.clone();
        }
        let mut grouped = BTreeMap::<_, Vec<_>>::new();
        for (session, status) in browser.open_conversation_families(self.stop_rows.sessions()) {
            let group = match Self::conversation_folder(browser, &session) {
                Some(path)
                    if browser.folders.get(path)
                        == Some(&crate::domain::FolderStatus::Unlinked) =>
                {
                    FolderFilter::Unlinked
                }
                Some(path) if path.is_absolute() => FolderFilter::Path(path.clone()),
                _ => FolderFilter::Unknown,
            };
            grouped.entry(group).or_default().push((session, status));
        }
        let mut rows = Vec::new();
        for row in browser.folder_tree().iter() {
            let depth = row.depth + 1;
            let group = &row.filter;
            rows.push(FolderPaneRow::Folder(row.clone()));
            let Some(members) = grouped.get(group) else {
                continue;
            };
            let families = crate::subagents::layout(
                members,
                |(session, _)| (session, browser.conversation_root(session)),
                &browser.subagent_groups,
            );
            let has_children = !families.is_empty();
            rows.extend(families.into_iter().map(|family| {
                let (session, status) = &members[family.index];
                FolderPaneRow::Conversation {
                    key: session.key.clone(),
                    group: group.clone(),
                    title: safe_text(&session.title),
                    status: *status,
                    depth: depth + family.depth,
                    family: family.group,
                }
            }));
            if has_children
                && let FolderFilter::Path(folder) = group
                && unresolved.contains(folder)
            {
                rows.push(FolderPaneRow::OpenTerminals {
                    folder: folder.clone(),
                    depth,
                });
            }
        }
        let rows = std::rc::Rc::new(rows);
        if self.stop_rows.is_empty() && browser.view_cache_enabled() {
            *self.browser_rows.folders.borrow_mut() = Some(FolderPaneCache {
                revision: browser.view_revision,
                scope,
                groups: browser.subagent_groups.clone(),
                unresolved,
                rows: rows.clone(),
            });
        }
        rows
    }

    fn sync_terminal_folders(&self, browser: &mut Browser) -> bool {
        browser.set_terminal_folders(
            self.terminals
                .borrow()
                .open_terminals()
                .map(|terminal| terminal.folder.clone())
                .collect(),
        )
    }

    fn folder_child_index(&self, _browser: &Browser, rows: &[FolderPaneRow]) -> Option<usize> {
        let selected = self.folder_navigation.selected_child.as_ref()?;
        rows.iter().position(|row| match (row, selected) {
            (FolderPaneRow::Conversation { key, .. }, FolderChild::Conversation(selected)) => {
                key == selected
            }
            (FolderPaneRow::OpenTerminals { folder, .. }, FolderChild::OpenTerminals(selected)) => {
                folder == selected
            }
            _ => false,
        })
    }

    fn folder_selection(&self, browser: &Browser, rows: &[FolderPaneRow]) -> Option<usize> {
        (!self.chooser_open())
            .then(|| self.folder_child_index(browser, rows))
            .flatten()
            .or_else(|| {
                rows.iter().position(
                    |row| matches!(row, FolderPaneRow::Folder(row) if row.filter == browser.folder),
                )
            })
    }

    fn folder_child(&self, browser: &Browser) -> Option<&FolderChild> {
        if self.chooser_open() {
            return None;
        }
        let selected = self.folder_navigation.selected_child.as_ref()?;
        self.folder_child_index(browser, &self.folder_rows(browser))?;
        Some(selected)
    }

    fn select_folder_row(&mut self, browser: &mut Browser, row: &FolderPaneRow) {
        if self.chooser_open() && !matches!(row, FolderPaneRow::Folder(_)) {
            return;
        }
        if !self.chooser_open() {
            self.selected_session_terminal = None;
            self.search_selected = None;
        }
        if let FolderPaneRow::Conversation { key, group, .. } = row {
            self.folder_navigation.selected_child = Some(FolderChild::Conversation(key.clone()));
            if &browser.folder != group {
                browser.select_folder(group.clone());
            }
        } else if let FolderPaneRow::OpenTerminals { folder, .. } = row {
            self.folder_navigation.selected_child =
                Some(FolderChild::OpenTerminals(folder.clone()));
            let group = FolderFilter::Path(folder.clone());
            if browser.folder != group {
                browser.select_folder(group);
            }
        } else if let FolderPaneRow::Folder(row) = row {
            self.folder_navigation.selected_child = None;
            if browser.folder != row.filter {
                browser.select_folder(row.filter.clone());
            }
        }
    }

    fn selected_session_terminal(&self, browser: &Browser) -> Option<u64> {
        if self.selected_session_terminal.is_none() && browser.selected.is_some() {
            return None;
        }
        let rows = self.session_rows(browser);
        let terminals = session_terminal_rows(browser, self, &rows.listed);
        let sessions = &rows.visible;
        let index = session_choice_index(browser, self, sessions, &terminals)?;
        terminals
            .get(index.checked_sub(sessions.len())?)
            .map(|terminal| terminal.id)
    }

    fn session_create_selected(&self, browser: &Browser) -> bool {
        self.session_create_folder.as_ref() == Some(&browser.folder) && can_create(browser)
    }

    fn coalesce_navigation(&self) -> bool {
        !self.modal_open() && !(self.terminal_focused() && self.terminals.borrow().active.is_some())
    }

    // Swapping dialog ownership never changes the visible drawer or PTY selection.
    fn select_dialog_area(&mut self, drawer: bool) {
        if self.dialog_area == drawer {
            return;
        }
        let mut dialogs = std::mem::take(&mut self.hidden_dialogs);
        self.swap_area_dialogs(&mut dialogs);
        self.hidden_dialogs = dialogs;
        self.dialog_area = drawer;
    }

    fn start_single_stop(
        &mut self,
        state: PathBuf,
        target: crate::worktree_discard::SessionTarget,
        plan: Option<crate::session_release_ui::StopPlan>,
    ) {
        self.stop_notice = None;
        self.stop_rows.update((
            target.session.clone(),
            StopStatus::Progress("Checking session activity…".into()),
        ));
        self.single_stop = Some((
            self.dialog_area,
            crate::session_release_ui::SingleStop::reviewed(
                state,
                target,
                self.terminals.get_mut(),
                plan,
            ),
        ));
    }

    fn expire_stop_rows(&mut self, browser: &Browser, now: std::time::Instant) -> bool {
        if self
            .stop_rows
            .deadline()
            .is_none_or(|deadline| deadline > now)
        {
            return false;
        }
        self.change_stop_rows(browser, |rows| rows.expire(now));
        true
    }

    fn change_stop_rows(
        &mut self,
        browser: &Browser,
        change: impl FnOnce(&mut stop_rows::StopRows),
    ) {
        let before = activity::rows(browser, &self.stop_rows);
        change(&mut self.stop_rows);
        let remaining: std::collections::HashSet<_> = activity::rows(browser, &self.stop_rows)
            .into_iter()
            .map(|row| row.session.key)
            .collect();
        for picker in [
            &mut self.open_sessions,
            &mut self.hidden_dialogs.open_sessions,
        ]
        .into_iter()
        .flatten()
        {
            let Some(index) = before
                .iter()
                .position(|row| Some(&row.session.key) == picker.selected.as_ref())
            else {
                continue;
            };
            if !remaining.contains(&before[index].session.key) {
                picker.selected = before[..index]
                    .iter()
                    .rev()
                    .chain(&before[index + 1..])
                    .find(|row| remaining.contains(&row.session.key))
                    .map(|row| row.session.key.clone());
            }
        }
    }

    fn stop_error(&mut self, browser: &Browser, reason: String) {
        let session = if let Some(picker) = &self.open_sessions {
            let rows = activity::rows(browser, &self.stop_rows);
            picker.target(&rows).map(|row| row.session.clone())
        } else {
            panel_session_key(browser, self)
                .ok()
                .flatten()
                .and_then(|key| session_details(browser, &key))
        };
        if let Some(session) = session {
            // A refused request must not erase earlier evidence.
            if self.stop_rows.get(&session.key).is_some() {
                self.stop_notice = Some((reason, None));
            } else {
                self.stop_rows.update((session, StopStatus::Failed(reason)));
            }
        } else {
            self.stop_notice = Some((
                reason,
                Some(std::time::Instant::now() + Duration::from_secs(20)),
            ));
        }
    }

    fn stop_status(&self) -> Option<&str> {
        self.stop_notice
            .as_ref()
            .filter(|(_, deadline)| deadline.is_none_or(|until| until > std::time::Instant::now()))
            .map(|(text, _)| text.as_str())
    }

    fn task_area(&self) -> usize {
        if self.dialog_area {
            self.transferred_workspace.depth() + 1
        } else {
            0
        }
    }

    fn swap_area_dialogs(&mut self, dialogs: &mut AreaDialogs) {
        std::mem::swap(&mut self.terminal_recovery, &mut dialogs.terminal_recovery);
        std::mem::swap(&mut self.open_sessions, &mut dialogs.open_sessions);
        std::mem::swap(&mut self.session_recovery, &mut dialogs.session_recovery);
        std::mem::swap(&mut self.editing, &mut dialogs.editing);
        std::mem::swap(&mut self.search_query, &mut dialogs.search_query);
        std::mem::swap(&mut self.search_selected, &mut dialogs.search_selected);
        std::mem::swap(&mut self.help, &mut dialogs.help);
        std::mem::swap(&mut self.help_query, &mut dialogs.help_query);
        std::mem::swap(&mut self.help_selected, &mut dialogs.help_selected);
        std::mem::swap(&mut self.help_entries, &mut dialogs.help_entries);
        std::mem::swap(&mut self.help_control, &mut dialogs.help_control);
        std::mem::swap(&mut self.search_control, &mut dialogs.search_control);
        std::mem::swap(&mut self.source_control, &mut dialogs.source_control);
        std::mem::swap(&mut self.relink_back, &mut dialogs.relink_back);
        std::mem::swap(&mut self.relink_scroll, &mut dialogs.relink_scroll);
        std::mem::swap(
            &mut self.relink_scroll_limit,
            &mut dialogs.relink_scroll_limit,
        );
        std::mem::swap(&mut self.info, &mut dialogs.info);
        std::mem::swap(&mut self.commit_info, &mut dialogs.commit_info);
        std::mem::swap(
            &mut self.working_changes_dialog,
            &mut dialogs.working_changes_dialog,
        );
        std::mem::swap(&mut self.stop_notice, &mut dialogs.stop_notice);
        std::mem::swap(&mut self.message, &mut dialogs.message);
        std::mem::swap(&mut self.preparing, &mut dialogs.preparing);
        std::mem::swap(&mut self.source_picker, &mut dialogs.source_picker);
        std::mem::swap(
            &mut self.pending_worktree_target,
            &mut dialogs.pending_worktree_target,
        );
        std::mem::swap(
            &mut self.new_session_dialog,
            &mut dialogs.new_session_dialog,
        );
        std::mem::swap(
            &mut self.creation_destination,
            &mut dialogs.creation_destination,
        );
        std::mem::swap(&mut self.creation_folder, &mut dialogs.creation_folder);
        std::mem::swap(
            &mut self.automatic_creation,
            &mut dialogs.automatic_creation,
        );
        std::mem::swap(&mut self.worktree_picker, &mut dialogs.worktree_picker);
        std::mem::swap(
            &mut self.transcript_dialogs,
            &mut dialogs.transcript_dialogs,
        );
        std::mem::swap(&mut self.relink, &mut dialogs.relink);
        std::mem::swap(&mut self.folder_move, &mut dialogs.folder_move);
        std::mem::swap(&mut self.worktree_create, &mut dialogs.worktree_create);
        std::mem::swap(&mut self.error_dialog, &mut dialogs.error_dialog);
    }

    fn apply_git_layout(&mut self, layout: &PanelLayout) {
        self.git_details_visible = layout.details.is_some();
        if self.git_details_visible {
            self.workspace_keyboard.git_actions = false;
        } else {
            self.git_details_focused = false;
        }
    }

    fn normalize_focus(&mut self) {
        self.git_focus = self.drawer_open && self.drawer_git;
        if !self.git_focus {
            self.workspace_keyboard.git_actions = false;
            self.git_details_visible = false;
            self.git_details = None;
            self.working_changes = None;
            self.git_details_key = None;
            self.git_details_focused = false;
        }
        if !self.history.present() {
            self.git_details_tab = 0;
        }
        self.focus = if self.drawer_open && !self.workspace_sessions {
            0
        } else {
            1
        };
        if self.drawer_open && !self.workspace_sessions {
            self.session_create_folder = None;
        }
        self.folders_hidden = false;
        self.git_hidden = false;
    }

    fn drawer_visible(&self) -> bool {
        self.drawer_open
    }

    fn show_workspace_tab(&mut self, tab: usize) {
        if tab != 0 {
            self.project_filter = Default::default();
        }
        self.drawer_open = true;
        self.select_dialog_area(true);
        self.tree_over_git = tab == 0 && self.content_tab() == 2;
        self.workspace_sessions = tab == 1;
        self.drawer_git = tab == 2;
        if self.content_tab() != 2 {
            self.transferred_workspace.git_row = None;
        }
        self.editing = self.workspace_sessions;
        if self.workspace_sessions {
            self.search_control = 0;
        }
        self.normalize_focus();
    }

    fn content_tab(&self) -> usize {
        if self.drawer_git || self.tree_over_git {
            2
        } else {
            1
        }
    }

    fn workspace_search_visible(&self) -> bool {
        self.drawer_open && self.context() == 1
    }

    fn workspace_search_input(&self) -> bool {
        self.workspace_search_visible()
            && self.editing
            && !self.modal_open()
            && self.checkout_modal().is_none()
    }

    fn paste_workspace_search(&mut self, text: &str) -> bool {
        if !self.workspace_search_input() || !matches!(self.search_control, 0 | 4) {
            return false;
        }
        let original_len = self.search_query.len();
        self.search_query
            .extend(text.chars().filter(|c| !c.is_control()));
        if self.search_query.len() != original_len {
            self.search_control = 0;
            self.search_selected = None;
            self.selected_session_terminal = None;
        }
        true
    }

    fn cycle_workspace_tab(&mut self, browser: &mut Browser, forward: bool) {
        let tabs: &[usize] = if self.can_open_git() {
            &[0, 1, 2]
        } else if self.workspace.active.is_some() {
            &[0, 1]
        } else {
            &[0]
        };
        let index = tabs
            .iter()
            .position(|tab| *tab == self.context())
            .unwrap_or(0);
        let offset = if forward { 1 } else { tabs.len() - 1 };
        self.select_workspace_mode(browser, tabs[(index + offset) % tabs.len()]);
    }

    fn toggle_drawer(&mut self) {
        // Keep an active operation attached to its menu until it returns.
        if self.drawer_open
            && self.transferred_workspace.depth() > 0
            && (self.preparing
                || self.folder_move.as_ref().is_some_and(|m| m.busy)
                || self.relink.as_ref().is_some_and(|m| m.busy)
                || self.worktree_create.as_ref().is_some_and(|m| m.executing)
                || self.discard.as_ref().is_some_and(|m| m.executing())
                || self.single_stop.is_some()
                || self.session_release.as_ref().is_some_and(|m| m.executing()))
        {
            return;
        }
        if self.drawer_open {
            self.workspace.cancel_resolution();
        }
        self.drawer_open = !self.drawer_open;
        self.select_dialog_area(self.drawer_open);
        if self.drawer_open && self.workspace_sessions {
            self.editing = true;
            if !self.modal_open() {
                self.search_control = 0;
            }
        }
        self.normalize_focus();
    }

    fn active_transcript_draft(&self) -> Option<&project_transcripts::Draft> {
        // Browser drawing can query focus while it already holds the terminal
        // manager. The draft overlay belongs to the fullscreen terminal path.
        let id = self.terminals.try_borrow().ok()?.active?;
        self.transcript_drafts.for_terminal(id)
    }

    fn continuation_input(&mut self, event: &Event) -> bool {
        if self.drawer_open || self.active_transcript_draft().is_none() {
            return false;
        }
        match self.workflow_modal() {
            Some(Modal::TranscriptDraft(_)) => {}
            None if !self.checkout_preview.has_dialog() && !self.review_captures_input() => {}
            _ => return false,
        }
        self.transcript_drafts
            .input(self.terminals.get_mut(), event)
    }

    fn modal_open(&self) -> bool {
        self.preparing || self.workflow_modal().is_some()
    }

    fn workflow_modal(&self) -> Option<Modal<'_>> {
        if let Some(editor) = &self.binding_editor {
            return Some(Modal::Bindings(editor));
        }
        // Recovery and reports take precedence over the dialog that opened them.
        if let Some(dialog) = &self.terminal_recovery {
            Some(Modal::TerminalRecovery(dialog))
        } else if let Some(dialog) = &self.error_dialog {
            Some(Modal::Error(dialog))
        } else if let Some(modal) = &self.session_release {
            Some(Modal::SessionRelease(modal))
        } else if let Some(modal) = &self.discard {
            Some(Modal::Discard(modal))
        } else if let Some(modal) = &self.worktree_create {
            Some(Modal::WorktreeCreate(modal))
        } else if let Some(modal) = &self.folder_move {
            Some(Modal::FolderMove(modal))
        } else if let Some(info) = &self.commit_info {
            Some(Modal::CommitInfo(info))
        } else if let Some(changes) = &self.working_changes_dialog {
            Some(Modal::WorkingChanges(changes))
        } else if let Some(info) = &self.info {
            Some(Modal::SessionInfo(info))
        } else if self.preparing {
            Some(Modal::PreparingResume)
        } else if let Some(failure) = &self.session_jump_failure {
            Some(Modal::SessionJumpFailure(failure))
        } else if let Some(picker) = &self.open_sessions {
            if self.help {
                Some(Modal::Help)
            } else {
                Some(Modal::OpenSessions(picker))
            }
        } else if let Some(modal) = &self.relink {
            Some(Modal::Relink(modal))
        } else if let Some(picker) = &self.session_recovery {
            Some(Modal::SessionRecovery(picker))
        } else if self.editing && !self.drawer_open {
            Some(Modal::Search)
        } else if let Some(destination) = &self.creation_destination {
            Some(Modal::ChooseFolder(destination))
        } else if let Some(selected) = self.source_picker {
            Some(Modal::Harness(selected))
        } else if self.help {
            Some(Modal::Help)
        } else if !self.drawer_open
            && let Some(draft) = self.active_transcript_draft().filter(|draft| draft.visible)
        {
            Some(Modal::TranscriptDraft(draft))
        } else {
            self.worktree_picker
                .as_ref()
                .map(Modal::WorktreePicker)
                .or_else(|| {
                    self.transcript_dialogs
                        .picker
                        .as_ref()
                        .map(Modal::ProjectTranscripts)
                })
        }
    }

    fn checkout_modal(&self) -> Option<Modal<'_>> {
        if self.transferred_workspace.preview_covered
            || !matches!(self.workflow_modal(), None | Some(Modal::OpenSessions(_)))
        {
            return None;
        }
        if self.checkout_preview.checkout_dialog() {
            Some(Modal::CheckoutSetup)
        } else if self.checkout_preview.checkout_run_visible() {
            Some(Modal::CheckoutReview)
        } else {
            None
        }
    }

    fn dialog_owner(&self) -> Option<DialogOwner> {
        if let Some(modal) = self.checkout_modal().or_else(|| self.workflow_modal()) {
            return modal.control_owner();
        }
        (self.drawer_open && self.workspace_sessions && self.editing).then_some(DialogOwner::Search)
    }

    fn list_surface(&self) -> Option<mouse::Surface> {
        use mouse::Surface;
        Some(match self.workflow_modal() {
            Some(Modal::Help) => Surface::Menu,
            Some(Modal::Search) => Surface::Search,
            Some(Modal::ChooseFolder(_)) => Surface::Paths,
            Some(Modal::Harness(_)) => Surface::Source,
            Some(Modal::OpenSessions(p)) if p.history.focused => Surface::SessionHistory,
            Some(Modal::OpenSessions(_)) => Surface::OpenSessions,
            Some(Modal::SessionRecovery(_)) => Surface::SessionRecovery,
            Some(Modal::WorktreePicker(_)) => Surface::Worktrees,
            Some(Modal::ProjectTranscripts(_)) => Surface::ProjectTranscripts,
            Some(Modal::Relink(_) | Modal::FolderMove(_)) => Surface::Paths,
            Some(_) => return None,
            None if self.terminal_focused() && self.terminals.borrow().active.is_some() => {
                return None;
            }
            None if self.git_details_focused => return None,
            None => match self.context() {
                0 if self.project_filter.active() => Surface::Projects,
                0 => Surface::Folders,
                1 => Surface::Sessions,
                _ => Surface::Git,
            },
        })
    }

    fn terminal_focused(&self) -> bool {
        !self.drawer_open && self.context() == 1 && !self.modal_open()
    }

    fn visible_conversation(
        &self,
        browser: &Browser,
        outer_focused: bool,
    ) -> Option<crate::domain::SessionKey> {
        if !outer_focused
            || !self.terminal_focused()
            || self.checkout_preview.has_dialog()
            || self.review_captures_input()
        {
            return None;
        }
        let terminals = self.terminals.borrow();
        let active = terminals.displayed_terminal()?;
        let terminal = terminals
            .open_terminals()
            .find(|terminal| terminal.id == active && !terminal.is_closing())?;
        terminals.context_key(terminal, browser).cloned()
    }

    fn review_captures_input(&self) -> bool {
        matches!(self.checkout_modal(), Some(Modal::CheckoutReview))
    }

    /// Local changes take effect immediately. Other views publish their own
    /// sessions directly as well as via hosts that support review metadata.
    fn sync_reviews(&mut self, browser: &mut Browser) -> bool {
        use crate::{domain::RuntimeStatus, terminal_host::ActiveReview};
        let terminals = self.terminals.get_mut();
        let local = self.checkout_preview.reviewing().and_then(|(key, pid)| {
            let blocked = matches!(
                browser.runtime_status(key),
                RuntimeStatus::Waiting { .. } | RuntimeStatus::Error
            );
            (!blocked).then(|| ActiveReview {
                key: key.clone(),
                pid,
            })
        });
        let publish = terminals.local_review != local;
        terminals.local_review = local;
        let mut keys = terminals.remote_reviews.clone();
        keys.extend(
            terminals
                .review_registry
                .sync(terminals.local_review.as_ref())
                .iter()
                .cloned(),
        );
        if let Some(review) = &terminals.local_review {
            keys.insert(review.key.clone());
        }
        if keys == browser.reviewing {
            return publish;
        }
        browser.reviewing = keys;
        browser.invalidate_views();
        true
    }

    fn checkout_preview_owner(&self, browser: &Browser) -> Option<crate::checkout_preview::Owner> {
        let terminals = self.terminals.borrow();
        let id = terminals.active?;
        let terminal = terminals
            .open_terminals()
            .find(|terminal| terminal.id == id)?;
        (!terminal.is_closing()).then(|| crate::checkout_preview::Owner {
            key: terminals.context_key(terminal, browser).cloned(),
            folder: terminals.context_folder(terminal, browser).to_owned(),
        })
    }

    fn context(&self) -> usize {
        if self.git_focus { 2 } else { self.focus }
    }
}

fn refresh_recovery(state: Option<&std::path::Path>, view: &mut View) -> Option<(usize, bool)> {
    view.recovery_available = false;
    let state = state?;
    let result = (|| {
        let queue = crate::move_session::recovery::queue(state)?;
        let folder = crate::folder_move::pending(state)
            .map_err(|e| format!("Cannot inspect folder-move journal: {e}"))?;
        Ok::<_, String>((queue.len(), folder.is_some()))
    })();
    match result {
        Ok((count, folder)) => {
            view.recovery_available = count > 0 || folder;
            Some((count, folder))
        }
        Err(error) => {
            view.message = Some(error);
            None
        }
    }
}

fn light_background([r, g, b]: [u8; 3]) -> bool {
    u32::from(r) * 212 + u32::from(g) * 715 + u32::from(b) * 73 >= 128_000
}

fn selection_style(focused: bool, background: Option<[u8; 3]>) -> Style {
    if !focused {
        return Style::default().add_modifier(Modifier::DIM);
    }
    let style = Style::default().add_modifier(Modifier::BOLD);
    let Some([r, g, b]) = background else {
        return style;
    };
    let light = light_background([r, g, b]);
    let target = if light { 0 } else { 255 };
    let [r, g, b] =
        [r, g, b].map(|channel| ((u16::from(channel) * 91 + target * 9 + 50) / 100) as u8);
    style.bg(Color::Rgb(r, g, b))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LayoutMode {
    Columns,
    Stacked,
    #[default]
    Single,
}

impl LayoutMode {
    fn for_size(width: u16, height: u16) -> Self {
        if width >= 120 && height >= 12 {
            Self::Columns
        } else {
            Self::Single
        }
    }
}

#[derive(Debug)]
struct PanelLayout {
    mode: LayoutMode,
    folders: Option<Rect>,
    sessions: Option<Rect>,
    git: Option<Rect>,
    details: Option<Rect>,
}

impl PanelLayout {
    fn git_history_area(&self) -> Option<Rect> {
        self.git.filter(|area| area.width >= 12 && area.height >= 4)
    }
}

const GIT_DETAILS_PADDING: Padding = Padding::new(2, 2, 1, 1);

// Only confirmed ownership may reserve Git panel space. Discovery stays off the
// render path, and effective ownership preserves the panel during refreshes.
fn selected_git_context(browser: &Browser) -> Option<&crate::git_discovery::Outcome> {
    let FolderFilter::Path(path) = &browser.folder else {
        return None;
    };
    git_context_at(browser, path)
}

fn git_context_at<'a>(
    browser: &'a Browser,
    path: &Path,
) -> Option<&'a crate::git_discovery::Outcome> {
    browser
        .ownership
        .get(path)
        .and_then(|record| record.effective())
}

#[derive(Default)]
struct GitLocation {
    folder: Option<PathBuf>,
    open: bool,
}

impl GitLocation {
    async fn sync(&mut self, browser: &Browser, view: &mut View, terminal: Option<&Path>) {
        use crate::git_discovery::Outcome;

        let workspace = view.workspace.active.as_ref();
        let target = workspace.and_then(crate::workspace::Workspace::common_dir);
        let opening = view.git_focus && !self.open;
        self.open = view.git_focus;

        // A terminal can belong to a different workspace. Only use its checkout
        // once discovery has confirmed that it shares this repository.
        let folder = terminal
            .filter(|path| {
                matches!(
                    git_context_at(browser, path),
                    Some(Outcome::Repository { repository, root: Some(_) })
                        if Some(repository.common_dir.as_path()) == target
                )
            })
            .or_else(|| workspace.map(|w| w.selected_path.as_path()));
        if folder.is_some_and(|path| {
            browser
                .ownership
                .get(path)
                .is_none_or(|record| record.outcome.is_none() && record.previous.is_none())
        }) {
            self.open = false;
            return;
        }
        let checkout = match folder.and_then(|path| git_context_at(browser, path)) {
            Some(Outcome::Repository { root, .. }) => root.as_deref(),
            _ => None,
        };
        let changed = folder != self.folder.as_deref();
        let follow = checkout.is_some_and(|root| {
            (changed && folder == Some(root))
                || (opening && workspace.is_some_and(|w| root != w.root))
        });
        if changed || view.folder_navigation.pending() {
            view.git_navigation_loading = target.is_some();
            view.git_navigation_error = false;
        }
        if follow {
            view.mouse_scroll.remove(mouse::Surface::Git);
            view.git_sessions.borrow_mut().follow();
        }
        self.folder = folder.map(Path::to_owned);
        view.history
            .checkout(checkout.map(Path::to_owned), follow)
            .await;
    }
}

fn selected_git_repository(browser: &Browser) -> Option<&std::path::PathBuf> {
    match selected_git_context(browser) {
        Some(crate::git_discovery::Outcome::Repository { repository, .. }) => {
            Some(&repository.common_dir)
        }
        _ => None,
    }
}

fn git_preview_pending(browser: &Browser, view: &View) -> bool {
    view.folder_navigation.pending()
        || view.git_navigation_loading
        || (selected_git_repository(browser).is_some()
            && view.history.repository().as_ref() != selected_git_repository(browser))
}

fn git_preview_blocked(browser: &Browser, view: &View) -> bool {
    git_preview_pending(browser, view) || view.git_navigation_error
}

fn finish_git_navigation(view: &mut View) {
    if view.git_navigation_loading && view.history.navigation_ready() {
        view.git_navigation_loading = false;
        view.git_navigation_error = view.history.error.is_some();
    } else if view.git_navigation_error
        && view.history.error.is_none()
        && view.history.navigation_ready()
    {
        view.git_navigation_error = false;
    }
}

fn cache_git_preview(frame: &mut Frame<'_>, area: Rect, view: &View, folder: &FolderFilter) {
    let inner = git_pane_header("Git Worktrees", false).inner(area);
    let mut snapshot = ratatui::buffer::Buffer::empty(Rect::new(0, 0, inner.width, inner.height));
    for y in 0..inner.height {
        for x in 0..inner.width {
            snapshot[(x, y)] = frame.buffer_mut()[(inner.x + x, inner.y + y)].clone();
        }
    }
    *view.git_preview.borrow_mut() = Some((folder.clone(), snapshot));
}

fn draw_git_preview(frame: &mut Frame<'_>, area: Rect, view: &View, folder: &FolderFilter) {
    let block = git_pane_header("Git Worktrees", view.git_focus && !view.git_details_focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if let Some((_, snapshot)) = view
        .git_preview
        .borrow()
        .as_ref()
        .filter(|(cached, _)| cached == folder)
    {
        for y in 0..inner.height.min(snapshot.area.height) {
            for x in 0..inner.width.min(snapshot.area.width) {
                let cell = &snapshot[(x, y)];
                // Never copy half a wide glyph at the new right edge.
                if x as usize + unicode_width::UnicodeWidthStr::width(cell.symbol())
                    > inner.width as usize
                {
                    continue;
                }
                let target = &mut frame.buffer_mut()[(inner.x + x, inner.y + y)];
                *target = cell.clone();
            }
        }
    } else {
        frame.render_widget(Paragraph::new("Loading Git preview…"), inner);
    }
}

#[cfg(test)]
pub(crate) fn select_git_fixture(browser: &mut Browser, repository: &str) {
    let path = std::path::PathBuf::from(repository);
    browser.folder = FolderFilter::Path(path.clone());
    browser.apply_ownership(
        browser.git_generation,
        path.clone(),
        crate::git_discovery::Outcome::Repository {
            repository: crate::git::Directory {
                common_dir: path.clone(),
                git_dir: path,
            },
            root: None,
        },
    );
}

// Shared by drawing, input navigation, Git scheduling, and terminal sizing.
// Total dimensions choose the mode so footer messages cannot change it.
fn panel_layout(
    area: Rect,
    terminal_height: u16,
    view: &View,
    browser: &Browser,
    present: bool,
) -> PanelLayout {
    let mut area = area;
    if let Some((_, destination_area)) = relocation_destination_row(view, area) {
        area.height = area.height.saturating_sub(destination_area.height);
    }
    let mode = LayoutMode::for_size(area.width, terminal_height);
    view.layout_mode.set(mode);
    let mut result = PanelLayout {
        mode,
        folders: None,
        sessions: None,
        git: None,
        details: None,
    };
    if !view.drawer_open {
        return result;
    }
    if view.context() == 0 {
        result.folders = Some(area);
        return result;
    }
    if view.drawer_git && present && !git_preview_blocked(browser, view) {
        let min_width = crate::commit_info::PANEL_MIN_WIDTH
            + GIT_DETAILS_PADDING.left
            + GIT_DETAILS_PADDING.right
            + 2;
        let min_height = crate::commit_info::PANEL_MIN_HEIGHT
            + GIT_DETAILS_PADDING.top
            + GIT_DETAILS_PADDING.bottom
            + 2;
        if area.width / 2 < min_width || area.height < min_height {
            result.git = Some(area);
            return result;
        }
        let details_width = (area.width / 3).clamp(min_width, 50);
        let git = Rect {
            width: view
                .details_split
                .size(area.width, area.width - details_width),
            ..area
        };
        result.git = Some(git);
        result.details = Some(Rect {
            x: git.right(),
            width: area.width - git.width,
            ..area
        });
        return result;
    }
    if view.workspace_search_visible() {
        result.sessions = Some(area);
    } else {
        result.git = Some(area);
    }
    result
}

fn draw_rail(frame: &mut Frame<'_>, area: Rect, mode: LayoutMode, title: &str) {
    let mut rail = workspace_block(false)
        .borders(if mode == LayoutMode::Columns {
            Borders::LEFT
        } else {
            Borders::TOP
        })
        .title_style(Style::default().fg(Color::DarkGray));
    if mode != LayoutMode::Columns {
        rail = rail.title(title);
    }
    frame.render_widget(rail, area);
}

static ENHANCED_INPUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn reset_input() -> bool {
    if ENHANCED_INPUT.swap(false, std::sync::atomic::Ordering::Relaxed) {
        let _ = execute!(io::stdout(), crossterm::style::Print("\x1b[<u"));
        return true;
    }
    false
}
fn discard_pending_reports() {
    // Key releases generated before the terminal processed the keyboard pop
    // can still be queued on the tty. Never flush after returning it to the shell.
    #[cfg(unix)]
    {
        // A panic hook may have already restored the terminal before Drop.
        if terminal::is_raw_mode_enabled().unwrap_or(false) {
            // SAFETY: tcflush only operates on the active terminal's input queue.
            unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) };
        }
    }
}
fn restore() {
    if reset_input() {
        discard_pending_reports();
    }
    let _ = terminal::disable_raw_mode();
    let _ = execute!(
        io::stdout(),
        event::DisableMouseCapture,
        event::DisableBracketedPaste,
        event::DisableFocusChange,
        LeaveAlternateScreen,
        crossterm::cursor::Show
    );
}
// A direct flag is observed by the UI loop even if the async signal driver stalls.
struct ShutdownSignals {
    terminate: std::sync::Arc<std::sync::atomic::AtomicBool>,
    interrupt: std::sync::Arc<std::sync::atomic::AtomicBool>,
    resize: std::sync::Arc<std::sync::atomic::AtomicBool>,
    registrations: Vec<signal_hook::SigId>,
}
impl ShutdownSignals {
    fn new() -> io::Result<Self> {
        let mut guard = Self {
            terminate: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            interrupt: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            resize: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            registrations: Vec::new(),
        };
        for (signal, flag) in [
            (signal_hook::consts::SIGTERM, guard.terminate.clone()),
            (signal_hook::consts::SIGINT, guard.interrupt.clone()),
            #[cfg(unix)]
            (signal_hook::consts::SIGWINCH, guard.resize.clone()),
        ] {
            guard
                .registrations
                .push(signal_hook::flag::register(signal, flag)?);
        }
        Ok(guard)
    }
}
impl Drop for ShutdownSignals {
    fn drop(&mut self) {
        for registration in self.registrations.drain(..) {
            signal_hook::low_level::unregister(registration);
        }
    }
}

#[derive(Default)]
struct TerminalGuard {
    active: bool,
    pending_reports: bool,
}
impl TerminalGuard {
    fn enhanced(&mut self, supported: bool) -> io::Result<()> {
        if supported && !ENHANCED_INPUT.swap(true, std::sync::atomic::Ordering::Relaxed) {
            execute!(io::stdout(), crossterm::style::Print("\x1b[>31u"))?;
        }
        Ok(())
    }
    fn activate(&mut self) -> io::Result<()> {
        terminal::enable_raw_mode()?;
        self.active = true;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            event::EnableMouseCapture,
            event::EnableBracketedPaste,
            event::EnableFocusChange
        )?;
        #[cfg(unix)]
        execute!(io::stdout(), crossterm::style::Print("\x1b[?u\x1b[c"))?;
        Ok(())
    }
    fn stop_reporting(&mut self) {
        self.pending_reports |= reset_input();
    }
    fn suspend(&mut self) -> io::Result<()> {
        self.stop_reporting();
        if std::mem::take(&mut self.pending_reports) {
            discard_pending_reports();
        }
        terminal::disable_raw_mode()?;
        execute!(
            io::stdout(),
            event::DisableMouseCapture,
            event::DisableBracketedPaste,
            event::DisableFocusChange,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        )?;
        self.active = false;
        Ok(())
    }
}
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            if self.pending_reports {
                discard_pending_reports();
            }
            restore();
        }
    }
}
fn block(title: &str, focused: bool) -> Block<'_> {
    let color = if focused {
        Color::Cyan
    } else {
        Color::DarkGray
    };
    bordered_block(focused, color).title(title)
}

pub(crate) fn workspace_block<'a>(focused: bool) -> Block<'a> {
    let color = if focused {
        Color::Rgb(91, 124, 128)
    } else {
        Color::Rgb(82, 82, 82)
    };
    bordered_block(focused, color)
}

fn bordered_block<'a>(focused: bool, color: Color) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(if focused {
            BorderType::Thick
        } else {
            BorderType::Plain
        })
        .border_style(Style::default().fg(color))
}

fn git_pane_header(title: &str, focused: bool) -> Block<'static> {
    let title = if focused {
        format!("› {title}")
    } else {
        title.to_owned()
    };
    Block::default()
        .title(title)
        .title_style(Style::default().fg(if focused { Color::Cyan } else { Color::Gray }))
}

/// Keep the counter inside the corners and reserve its columns before truncating the title.
fn git_history_block(
    area: Rect,
    focused: bool,
    count: Option<usize>,
    more_above: bool,
    more_below: bool,
) -> Block<'static> {
    let mut indicators = Vec::new();
    if let Some(count) = count {
        indicators.push(count.to_string());
    }
    if more_above {
        indicators.push("↑".into());
    }
    if more_below {
        indicators.push("↓".into());
    }
    let counter = (!indicators.is_empty()).then(|| format!(" {} ", indicators.join(" ")));
    let available = usize::from(area.width);
    let counter =
        counter.filter(|text| unicode_width::UnicodeWidthStr::width(text.as_str()) <= available);
    let title_width = available.saturating_sub(counter.as_ref().map_or(0, |text| {
        unicode_width::UnicodeWidthStr::width(text.as_str())
    }));
    let title_width = title_width.saturating_sub(if focused { 2 } else { 0 });
    let title = &"Git Worktrees"[..title_width.min("Git Worktrees".len())];
    let mut block = git_pane_header(title, focused);
    if let Some(counter) = counter {
        block = block.title(
            Line::from(counter).right_aligned().style(
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
        );
    }
    block
}

fn pane_block(title: &str, focused: bool) -> Block<'_> {
    workspace_block(focused)
        .title(title)
        .padding(ratatui::widgets::Padding::new(0, 0, 1, 0))
}

#[cfg(test)]
mod git_counter_tests {
    use super::*;
    use ratatui::{buffer::Buffer, widgets::Widget};

    #[test]
    fn narrow_history_heading_reserves_the_counter() {
        let area = Rect::new(0, 0, 12, 5);
        for focused in [false, true] {
            for (count, above, expected) in [
                (Some(12345), true, " 12345 ↑ "),
                (Some(1), true, " 1 ↑ "),
                (Some(0), false, " 0 "),
                (None, true, " ↑ "),
            ] {
                let mut buffer = Buffer::empty(area);
                git_history_block(area, focused, count, above, false).render(area, &mut buffer);
                let start = area.right() - expected.chars().count() as u16;
                let text: String = (start..area.right())
                    .map(|x| buffer[(x, 0)].symbol())
                    .collect();
                assert_eq!(text, expected);
                assert_eq!(buffer[(0, 0)].symbol(), if focused { "›" } else { "G" });
            }
        }
    }
}

#[derive(Default)]
struct IdleGate {
    dirty: bool,
    deadline: Option<std::time::Instant>,
}
impl IdleGate {
    fn wake(&mut self) {
        self.dirty = true;
    }
    fn ready(&mut self, now: std::time::Instant, activity: bool) -> bool {
        let ready = self.dirty || activity || self.deadline.is_some_and(|deadline| now >= deadline);
        if ready {
            self.dirty = false;
            self.deadline = None;
        }
        ready
    }
}
const AGE_UNITS: [(i64, &str, &str); 6] = [
    (31_536_000, "year", "y"),
    (2_592_000, "month", "mo"),
    (604_800, "week", "w"),
    (86_400, "day", "d"),
    (3_600, "hour", "h"),
    (60, "minute", "m"),
];

fn age_delay(updated: i64, now: i64) -> u64 {
    let elapsed = now.saturating_sub(updated).max(0);
    if elapsed < 60 {
        return updated
            .saturating_add(60)
            .saturating_sub(now)
            .clamp(1, 86_400) as u64;
    }
    let units = AGE_UNITS.map(|(seconds, _, _)| seconds);
    let unit = units.into_iter().find(|unit| elapsed >= *unit).unwrap();
    let next_bucket = units
        .into_iter()
        .filter(|unit| *unit > elapsed)
        .map(|unit| unit - elapsed)
        .min()
        .unwrap_or(i64::MAX);
    (unit - elapsed % unit).min(next_bucket) as u64
}
fn next_age_update(browser: &Browser, view: &View, height: u16) -> Option<std::time::Instant> {
    if let Some(picker) = &view.open_sessions {
        return picker.age_deadline.get();
    }
    if view.editing {
        return view.search_age_deadline.get();
    }
    if view.help
        || view.error_dialog.is_some()
        || view.relink.is_some()
        || view.folder_move.is_some()
    {
        return None;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .min(i64::MAX as u64) as i64;
    let rows = view.session_rows(browser);
    let terminals = session_terminal_rows(browser, view, &rows.listed);
    let sessions = &rows.visible;
    let selected = if view.session_create_selected(browser) {
        sessions.len() + terminals.len()
    } else {
        sessions
            .iter()
            .position(|session| Some(&session.key) == browser.selected.as_ref())
            .unwrap_or(0)
    };
    let count = usize::from(height / 3).max(1);
    let start = selected.saturating_sub(count.saturating_sub(1));
    sessions
        .iter()
        .skip(start)
        .take(count)
        .map(|session| age_delay(session.updated_at, now))
        .min()
        .map(|seconds| std::time::Instant::now() + Duration::from_secs(seconds))
}

fn relative_time(updated_at: i64, now: i64) -> String {
    let elapsed = now.saturating_sub(updated_at).max(0);
    if let Some((seconds, unit, _)) = AGE_UNITS.iter().find(|(seconds, _, _)| elapsed >= *seconds) {
        let count = elapsed / seconds;
        return format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" });
    }
    "just now".into()
}

fn compact_age(updated_at: i64, now: i64) -> String {
    if updated_at <= 0 {
        return "—".into();
    }
    compact_elapsed(now.saturating_sub(updated_at))
}

fn compact_elapsed(elapsed: i64) -> String {
    AGE_UNITS
        .iter()
        .find(|(seconds, _, _)| elapsed >= *seconds)
        .map_or_else(
            || "<1m".into(),
            |(seconds, _, unit)| format!("{}{unit}", elapsed / seconds),
        )
}

// Hints occupy existing chrome, never a content row. Git leaves its scroll marker free.
fn draw_action_hint(frame: &mut Frame<'_>, area: Rect, terminal: bool, git: bool, view: &View) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let reserve = if git && area.width > 5 { 4 } else { 0 };
    let available = area.width.saturating_sub(2 + reserve);
    let short = if terminal {
        view.bindings.hint("session.background", "Ctrl+B")
    } else {
        view.bindings.hint("actions.open", "?")
    };
    let short = if project_filter::focused(view) {
        bindings::folder_shortcuts(&short)
    } else {
        short
    };
    let label = if terminal { "Browser" } else { "Actions" };
    let full = if short.is_empty() {
        format!(" {label} ")
    } else {
        format!(" {short} {label} ")
    };
    let hint = if available >= full.len() as u16 {
        full.as_str()
    } else {
        short.as_str()
    };
    let width = (hint.len() as u16).min(area.width.saturating_sub(reserve));
    let x = if available >= hint.len() as u16 {
        area.right() - 1 - reserve - width
    } else {
        area.x
    };
    if !terminal {
        view.actions_hit
            .set(Rect::new(x, area.bottom() - 1, width, 1));
    }
    frame.render_widget(
        Paragraph::new(hint).style(if view.workspace_actions_focused() {
            Style::default().fg(Color::Black).bg(Color::Cyan)
        } else {
            Style::default().fg(Color::Cyan)
        }),
        Rect::new(x, area.bottom() - 1, width, 1),
    );
}

fn is_unlinked(browser: &Browser, session: &crate::domain::SessionSummary) -> bool {
    session.cwd.as_ref().is_some_and(|path| {
        browser.folders.get(path) == Some(&crate::domain::FolderStatus::Unlinked)
    })
}
fn session_folder_notices(
    browser: &Browser,
    session: &crate::domain::SessionSummary,
    changed_label: &'static str,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    if browser
        .details
        .get(&session.key)
        .is_some_and(|detail| matches!(detail, Ok(Some(detail)) if detail.cwd != session.cwd))
    {
        spans.push(Span::styled(
            changed_label,
            Style::default().fg(Color::Rgb(255, 165, 0)),
        ));
    }
    if is_unlinked(browser, session) {
        if !spans.is_empty() {
            spans.push(Span::raw(" · "));
        }
        spans.push(Span::styled(
            "Unlinked",
            Style::default()
                .fg(Color::Rgb(255, 165, 0))
                .add_modifier(Modifier::BOLD),
        ));
    }
    spans
}

fn session_metadata(
    browser: &Browser,
    session: &crate::domain::SessionSummary,
    now: i64,
) -> Line<'static> {
    let mut spans = session_folder_notices(browser, session, "Folder changed · i Info");
    if !spans.is_empty() {
        spans.push(Span::raw(" · "));
    }
    spans.push(Span::styled(
        format!(
            "{} · {}",
            safe_text(&session.key.provider.0),
            relative_time(session.updated_at, now)
        ),
        Style::default().add_modifier(Modifier::DIM),
    ));
    Line::from(spans)
}

fn browser_footer(browser: &Browser, view: &View) -> String {
    let mut issues: Vec<_> = browser
        .diagnostics()
        .into_iter()
        .filter(|s| !s.complete)
        .map(|s| {
            format!(
                "{}: {}",
                safe_text(&s.source),
                safe_text(&s.error.unwrap_or_else(|| if s.warnings.is_empty() {
                    "refreshing".into()
                } else {
                    format!(
                        "{} ({} warnings; inventory incomplete)",
                        s.warnings[0],
                        s.warnings.len()
                    )
                }))
            )
        })
        .collect();
    if view.history.present()
        && !view.git_hidden
        && !(git_preview_pending(browser, view) && view.git_preview.borrow().is_some())
    {
        if let Some(notice) = view.history.notice() {
            issues.insert(0, safe_text(&notice));
        }
    }
    if let Some(error) = &view.git_watch_error {
        issues.insert(
            0,
            format!(
                "Git auto-update unavailable — r to refresh: {}",
                safe_text(error)
            ),
        );
    }
    for (source, spec) in browser.sources.iter().zip(&browser.specs) {
        if source.live_error.is_some() {
            issues.push(format!(
                "{}: live status unavailable",
                safe_text(&spec.label())
            ));
        }
    }
    if view.terminal_updates_degraded {
        issues.push(TERMINAL_UPDATE_WARNING.into());
    }
    let message = if view.preparing {
        "Preparing resume… Esc cancels".into()
    } else {
        view.stop_status()
            .or_else(|| view.workspace.resolving().then_some("Opening workspace…"))
            .or(view.message.as_deref())
            .map(safe_text)
            .unwrap_or_else(|| issues.join(" | "))
    };
    if view.stop_status().is_none()
        && view.git_watch_error.is_some()
        && !message.contains("Git auto-update unavailable")
    {
        format!("{} | {message}", issues[0])
    } else {
        message
    }
}

fn selected_git_session(browser: &Browser, view: &View) -> Option<crate::git_sessions::Annotation> {
    if git_preview_blocked(browser, view) {
        return None;
    }
    let mut presentation = view.git_sessions.borrow_mut();
    presentation.sync_with_retained(browser, &view.history, view.stop_rows.sessions());
    presentation.session().cloned()
}

fn selected_git_branch(browser: &Browser, view: &View) -> Option<String> {
    if !view.git_focus
        || view.git_details_focused
        || view.git_hidden
        || view.git_size_limited
        || git_preview_blocked(browser, view)
    {
        return None;
    }
    let mut presentation = view.git_sessions.borrow_mut();
    presentation.sync_with_retained(browser, &view.history, view.stop_rows.sessions());
    presentation.branch_name().map(str::to_owned)
}

fn preview_session(browser: &Browser, view: &View) -> Option<crate::domain::SessionSummary> {
    (view.drawer_open && view.git_focus && !view.git_hidden && !view.git_size_limited)
        .then(|| selected_git_session(browser, view))
        .flatten()
        .map(|a| a.session)
}

fn detached_git_session(browser: &Browser, view: &View) -> bool {
    view.context() == 2
        && !view.git_details_focused
        && selected_git_session(browser, view).is_some_and(|row| row.branch.is_none())
}

fn open_session_label(status: crate::domain::RuntimeStatus) -> &'static str {
    match status {
        crate::domain::RuntimeStatus::Unknown => "Open",
        _ => status.compact_label(),
    }
}

fn git_session_status_span(view: &View, status: crate::domain::DisplayStatus) -> Span<'static> {
    Span::styled(
        view.activity_animation.status_label(
            status,
            if status.reviewing {
                "Reviewing"
            } else if status.finished {
                "Finished"
            } else {
                open_session_label(status.runtime)
            },
        ),
        Style::default().fg(display_status_color(view, status)),
    )
}

fn display_status_color(view: &View, status: crate::domain::DisplayStatus) -> Color {
    if status.reviewing {
        crate::activity_animation::REVIEWING
    } else if status.finished {
        view.activity_animation.finished_color()
    } else {
        session_status_color(status.runtime)
    }
}

fn indicator_color(view: &View) -> Color {
    if view.terminal_background.is_some_and(light_background) {
        crate::activity_animation::VIOLET
    } else {
        crate::activity_animation::LAVENDER
    }
}

fn indicator_span(view: &View, symbol: &'static str) -> Span<'static> {
    Span::styled(symbol, Style::default().fg(indicator_color(view)))
}

fn pulsing_indicator(view: &View, symbol: &'static str) -> Span<'static> {
    view.activity_animation.note_indicator();
    indicator_span(view, symbol)
}

fn session_indicator(view: &View, location: SessionLocation) -> [Span<'static>; 2] {
    let marker = match location {
        SessionLocation::Here => indicator_span(view, "▣"),
        SessionLocation::Elsewhere => pulsing_indicator(view, "↪"),
        SessionLocation::Unmarked => Span::raw(" "),
    };
    [marker, Span::raw(" ")]
}

fn conversation_spans(status: Span<'static>, title: &str, count: usize) -> [Span<'static>; 2] {
    let mut label = format!(" · {title}");
    if count > 0 {
        label.push_str(&format!(" [{count}]"));
    }
    [status, Span::raw(label)]
}

fn git_session_spans(
    browser: &Browser,
    view: &View,
    (anchor, connector): (usize, Option<usize>),
    annotation: &crate::git_sessions::Annotation,
    tree: &str,
    grouped: bool,
    width: usize,
) -> Vec<Span<'static>> {
    let mut spans = view.history.session_spans(anchor, connector);
    let group = annotation.family.group;
    spans.push(Span::styled(
        if group.count > 0 {
            group.disclosure()
        } else {
            " "
        },
        Style::default().fg(Color::Cyan),
    ));
    spans.push(Span::styled(
        tree.to_owned(),
        Style::default().fg(Color::White),
    ));
    spans.extend(session_indicator(
        view,
        view.terminals
            .borrow()
            .session_location(&annotation.session.key),
    ));
    let title = safe_text(&annotation.session.title);
    if let Some(feedback) = view.stop_rows.get(&annotation.session.key) {
        let prefix_width: usize = spans.iter().map(Span::width).sum();
        spans.extend(feedback.spans(&title, width.saturating_sub(prefix_width)));
    } else {
        spans.extend(conversation_spans(
            git_session_status_span(
                view,
                browser.display_status(&annotation.session.key, annotation.status),
            ),
            &title,
            group.count,
        ));
    }
    if let Some(label) = annotation.label.as_ref().filter(|_| !grouped) {
        spans.push(Span::styled(
            format!("  {}", safe_text(label)),
            Style::default().fg(Color::DarkGray),
        ));
    }
    spans
}

enum Modal<'a> {
    Bindings(&'a bindings::Editor),
    CheckoutSetup,
    CheckoutReview,
    PreparingResume,
    TerminalRecovery(&'a crate::terminal_recovery::Dialog),
    Error(&'a crate::error_dialog::ErrorDialog),
    SessionRelease(&'a crate::session_release_ui::Modal),
    SessionJumpFailure(&'a session_navigation::JumpFailure),
    OpenSessions(&'a OpenSessionPicker),
    Discard(&'a crate::worktree_discard_ui::Modal),
    WorktreeCreate(&'a crate::worktree_create_ui::Modal),
    FolderMove(&'a crate::folder_move_ui::Modal),
    CommitInfo(&'a crate::commit_info::Dialog),
    WorkingChanges(&'a working_changes::Dialog),
    SessionInfo(&'a InfoModal),
    SessionRecovery(&'a session_recovery::Picker),
    Relink(&'a RelinkModal),
    Search,
    ChooseFolder(&'a CreationDestination),
    Harness(usize),
    Help,
    WorktreePicker(&'a WorktreePicker),
    ProjectTranscripts(&'a project_transcripts::Picker),
    TranscriptDraft(&'a project_transcripts::Draft),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DialogOwner {
    OpenSessions,
    SessionJumpFailure,
    Worktrees,
    Preview,
    Review,
    TerminalRecovery,
    Error,
    SessionRelease,
    Discard,
    WorktreeCreate,
    FolderMove,
    CommitInfo,
    WorkingChanges,
    SessionInfo,
    Relink,
    Search,
    ChooseFolder,
    Harness,
    Help,
}
impl Modal<'_> {
    fn control_owner(&self) -> Option<DialogOwner> {
        Some(match self {
            Self::OpenSessions(_) => DialogOwner::OpenSessions,
            Self::SessionJumpFailure(_) => DialogOwner::SessionJumpFailure,
            Self::WorktreePicker(_) => DialogOwner::Worktrees,
            Self::ProjectTranscripts(_) | Self::TranscriptDraft(_) => return None,
            Self::CheckoutSetup => DialogOwner::Preview,
            Self::CheckoutReview => DialogOwner::Review,
            Self::TerminalRecovery(_) => DialogOwner::TerminalRecovery,
            Self::Error(_) => DialogOwner::Error,
            Self::SessionRelease(_) => DialogOwner::SessionRelease,
            Self::Discard(_) => DialogOwner::Discard,
            Self::WorktreeCreate(_) => DialogOwner::WorktreeCreate,
            Self::FolderMove(_) => DialogOwner::FolderMove,
            Self::CommitInfo(_) => DialogOwner::CommitInfo,
            Self::WorkingChanges(_) => DialogOwner::WorkingChanges,
            Self::SessionInfo(_) => DialogOwner::SessionInfo,
            Self::Relink(_) => DialogOwner::Relink,
            Self::Search => DialogOwner::Search,
            Self::ChooseFolder(_) => DialogOwner::ChooseFolder,
            Self::Harness(_) => DialogOwner::Harness,
            Self::Help => DialogOwner::Help,
            _ => return None,
        })
    }
}

pub fn draw(frame: &mut Frame<'_>, browser: &Browser, view: &View) {
    draw_frame(frame, browser, view, &mut mouse::HitMap::default());
}

fn draw_frame(frame: &mut Frame<'_>, browser: &Browser, view: &View, hits: &mut mouse::HitMap) {
    let mut prompt = finished::Prompt::default();
    prompt.sync(view.finished_prompt(browser));
    draw_frame_with_prompt(frame, browser, view, hits, &prompt);
}

fn draw_frame_with_prompt(
    frame: &mut Frame<'_>,
    browser: &Browser,
    view: &View,
    hits: &mut mouse::HitMap,
    prompt: &finished::Prompt,
) {
    let finished = prompt.displayed.is_some();
    view.activity_animation
        .begin_frame(std::time::Instant::now(), indicator_color(view));
    view.open_highlight.row.set(None);
    hits.offsets = view.mouse_scroll.clone();
    view.actions_hit.set(Rect::default());
    let mut reminder = view.drawer_reminder.get();
    reminder.expire(std::time::Instant::now());
    view.drawer_reminder.set(reminder);
    view.terminals.borrow_mut().visible = false;
    view.session_preview.borrow_mut().terminals.visible = false;
    let area = frame.area();
    view.layout_mode
        .set(LayoutMode::for_size(area.width, area.height));

    let active = view.terminals.borrow().active;
    let modal = view.checkout_modal().or_else(|| view.workflow_modal());
    let highlight_mode = if view.open_sessions.is_some() {
        Some(mouse::Surface::OpenSessions)
    } else if view.drawer_open {
        Some(match view.context() {
            0 => mouse::Surface::Folders,
            1 => mouse::Surface::Sessions,
            _ => mouse::Surface::Git,
        })
    } else {
        None
    };
    if active.is_some() {
        draw_fullscreen_terminal(
            frame,
            browser,
            view,
            !view.drawer_open && modal.is_none() && !finished,
            hits,
        );
    } else if !view.drawer_open {
        frame.render_widget(
            Paragraph::new("[Workspace]").style(Style::default().fg(Color::Cyan)),
            Rect::new(0, area.height.saturating_sub(1), area.width, 1),
        );
        hits.add(
            Rect::new(0, area.height.saturating_sub(1), 11, 1),
            mouse::Target::Drawer,
        );
    }
    if finished {
        hits.block(area, mouse::Target::Barrier);
        crate::modal::draw_overlay(
            frame,
            view.terminal_background,
            Some(&view.activity_animation),
            |frame| prompt.draw(frame, browser, view),
        );
        return;
    }
    hits.terminal(view);
    if view.drawer_open {
        hits.block(area, mouse::Target::Barrier);
        crate::modal::draw_overlay(
            frame,
            view.terminal_background,
            Some(&view.activity_animation),
            |frame| draw_browser(frame, browser, view, hits),
        );
    }
    hits.add(view.actions_hit.get(), mouse::Target::Actions);
    if view.preparing || view.review_captures_input() {
        hits.block(area, mouse::Target::Barrier);
    }
    if let Some(modal) = modal {
        view.open_highlight.row.set(None);
        hits.block(
            area,
            match modal {
                Modal::Bindings(_) => mouse::Target::Bindings,
                _ => mouse::Target::Barrier,
            },
        );
        crate::modal::draw_overlay(
            frame,
            view.terminal_background,
            Some(&view.activity_animation),
            |frame| {
                if let Some(owner) = modal.control_owner() {
                    let controls = crate::modal::collect_controls(|| {
                        draw_modal(frame, browser, view, modal, hits)
                    });
                    let mut guard = 0;
                    if matches!(
                        owner,
                        DialogOwner::OpenSessions
                            | DialogOwner::Preview
                            | DialogOwner::Discard
                            | DialogOwner::SessionRelease
                            | DialogOwner::WorktreeCreate
                            | DialogOwner::ChooseFolder
                            | DialogOwner::FolderMove
                            | DialogOwner::Relink
                            | DialogOwner::TerminalRecovery
                    ) {
                        use std::hash::{Hash, Hasher};
                        let mut hash = std::hash::DefaultHasher::new();
                        for (rect, c) in &controls {
                            if matches!(c, crate::modal::Control::Bounds) {
                                for y in rect.y..rect.bottom() {
                                    for x in rect.x..rect.right() {
                                        frame.buffer_mut()[(x, y)].symbol().hash(&mut hash);
                                    }
                                }
                            }
                        }
                        guard = hash.finish();
                    }
                    for (rect, control) in controls {
                        match control {
                            crate::modal::Control::Bounds => {}
                            crate::modal::Control::Scroll(metrics) => {
                                let surface = if owner == DialogOwner::Review
                                    && view.checkout_preview.is_output_area(rect)
                                {
                                    mouse::Surface::PreviewOutput
                                } else {
                                    mouse::Surface::Dialog(owner)
                                };
                                hits.surface(rect, surface, metrics)
                            }
                            _ => hits.add(rect, mouse::Target::Dialog(owner, control, guard)),
                        }
                    }
                } else {
                    draw_modal(frame, browser, view, modal, hits);
                }
            },
        );
    }
    view.open_highlight.paint(
        frame,
        highlight_mode,
        active,
        view.terminal_background,
        std::time::Instant::now(),
    );
}

fn draw_fullscreen_terminal(
    frame: &mut Frame<'_>,
    browser: &Browser,
    view: &View,
    focused: bool,
    hits: &mut mouse::HitMap,
) {
    let mut area = frame.area();
    if area.height >= 4 {
        area.height -= 1;
        let mut bar = Rect::new(area.x, area.bottom(), area.width, 1);
        let preview = view.checkout_preview.label();
        let controls = [
            ("[Workspace]", Some(mouse::Target::Drawer)),
            ("Actions", Some(mouse::Target::Actions)),
        ]
        .into_iter()
        .chain(
            view.terminal_updates_degraded
                .then_some((TERMINAL_UPDATE_WARNING, None)),
        )
        .chain(
            view.active_transcript_draft()
                .filter(|draft| !draft.visible)
                .map(|_| ("F2 Transcript draft", None)),
        )
        .chain(preview.split(" · ").map(|part| {
            (
                part,
                match part {
                    "F5 Preview" => Some(mouse::Target::PreviewCommand(false)),
                    "Shift+F5 Edit" => Some(mouse::Target::PreviewCommand(true)),
                    _ => None,
                },
            )
        }));
        for (i, (label, target)) in controls.enumerate() {
            let label = view.bindings.coding_footer(label);
            let gap = match i {
                0 => "",
                1 => "  ",
                _ => " · ",
            };
            let width = unicode_width::UnicodeWidthStr::width(label.as_str()) as u16;
            let padding = unicode_width::UnicodeWidthStr::width(gap) as u16;
            if width + padding > bar.width {
                break;
            }
            frame.render_widget(
                Paragraph::new(gap),
                Rect {
                    width: padding,
                    ..bar
                },
            );
            bar.x += padding;
            let field = Rect { width, ..bar };
            if let Some(target) = target {
                hits.add(field, target);
            }
            let color = if label == TERMINAL_UPDATE_WARNING {
                Color::Yellow
            } else {
                Color::Cyan
            };
            frame.render_widget(
                Paragraph::new(label).style(Style::default().fg(color)),
                field,
            );
            bar.x += width;
            bar.width -= width + padding;
        }
    }
    let mut terminals = view.terminals.borrow_mut();
    let label = terminals
        .active_context_folder(browser)
        .and_then(|folder| crate::inline_terminal::WorktreeLabel::for_folder(browser, folder));
    terminals.draw_with_worktree(frame, area, focused, false, label.as_ref(), None);
    let mut reminder = view.drawer_reminder.get();
    let visible = reminder.visible(
        std::time::Instant::now(),
        focused && area.width >= 9 && area.height >= 3,
    );
    view.drawer_reminder.set(reminder);
    if visible {
        frame.render_widget(
            Paragraph::new(view.bindings.hint("sessions.toggle", "Alt+`"))
                .style(Style::default().fg(Color::DarkGray).bg(Color::Black)),
            Rect::new(area.x + 4, area.y + 2, area.width.saturating_sub(4), 1),
        );
    }
}

fn workspace_shell_rect(area: Rect) -> Rect {
    let width = area.width.saturating_sub(4).min(152);
    let height = area.height.saturating_sub(2).min(52);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

pub(crate) fn workspace_content(area: Rect) -> Rect {
    Block::bordered().inner(workspace_shell_rect(area))
}

fn draw_workspace_tabs(
    frame: &mut Frame<'_>,
    area: Rect,
    view: &View,
    hits: &mut mouse::HitMap,
) -> Rect {
    let edge = Style::default().fg(Color::Cyan);
    let available = [true, view.workspace.active.is_some(), view.can_open_git()];
    let visible = available.iter().filter(|v| **v).count() as u16;
    let gaps = visible.saturating_sub(1);
    let layouts = [
        (["Projects", "Sessions", "Git"], 12),
        (["Proj", "Sess", "Git"], 8),
        (["P", "S", "G"], 5),
        (["P", "S", "G"], 1),
    ];
    let (labels, inner_width) = layouts
        .into_iter()
        .find(|(_, width)| visible * (width + 2) + gaps <= area.width)
        .unwrap_or((["P", "S", "G"], 1));
    let field_width = inner_width + 2;
    let required = visible * field_width + gaps;
    let mut x = area.x + u16::from(area.width > required);
    let right = area.right();
    for (tab, label) in labels.into_iter().enumerate() {
        if !available[tab] || (required > area.width && tab != view.context()) {
            continue;
        }
        let field = Rect::new(x, area.y, field_width, 1);
        let label = if view.show_tab_hints() {
            if inner_width == 1 {
                (tab + 1).to_string()
            } else {
                format!("{} · {label}", tab + 1)
            }
        } else {
            label.to_owned()
        };
        let text = format!("[{label:^width$}]", width = usize::from(inner_width));
        let style = if tab == view.context() {
            Style::default().fg(Color::Black).bg(Color::Cyan)
        } else {
            edge
        };
        frame.render_widget(Paragraph::new(text).style(style), field);
        hits.add(field, mouse::Target::WorkspaceTab(tab));
        x = field.right().saturating_add(1);
    }

    Rect::new(x.min(right), area.y, right.saturating_sub(x), 1)
}

// Keep the verified path above the one-line footer so it can wrap within the workspace.
fn relocation_destination_row(view: &View, area: Rect) -> Option<(Paragraph<'static>, Rect)> {
    let destination = view
        .message
        .as_deref()?
        .strip_prefix(RELINK_SUCCESS)?
        .strip_prefix(" Destination: ")?;
    let paragraph = Paragraph::new(format!("Destination: {}", safe_text(destination)))
        .wrap(Wrap { trim: false });
    let height = paragraph
        .line_count(area.width)
        .min(usize::from(area.height.saturating_sub(1))) as u16;
    Some((
        paragraph,
        Rect::new(area.x, area.bottom() - height, area.width, height),
    ))
}

fn draw_workspace_footer(
    frame: &mut Frame<'_>,
    shell: Rect,
    browser: &Browser,
    view: &View,
    hits: &mut mouse::HitMap,
) {
    draw_action_hint(frame, shell, false, false, view);
    let y = shell.bottom() - 1;
    let left = shell.x + 1;
    let mut right = view.actions_hit.get().x;
    if view.context() == 2 && !view.git_details_focused && !view.git_size_limited {
        let hint = view.bindings.hint("git.info", "i");
        let label = format!(" {hint} Details ");
        let width = Line::from(label.as_str()).width() as u16;
        if !hint.is_empty() && width <= right.saturating_sub(left) {
            right -= width;
            let rect = Rect::new(right, y, width, 1);
            let command = if selected_git_session(browser, view).is_some() {
                Command::Info
            } else {
                Command::CommitInfo
            };
            hits.add(rect, mouse::Target::GitCommand(command));
            frame.render_widget(
                Paragraph::new(label).style(Style::default().fg(Color::Cyan)),
                rect,
            );
        }
    }
    let field = Rect::new(left, y, right.saturating_sub(left), 1);
    let mut text = browser_footer(browser, view);
    if let Some((destination, row)) =
        relocation_destination_row(view, Block::bordered().inner(shell))
    {
        if row.height > 0 && text.starts_with(RELINK_SUCCESS) {
            frame.render_widget(destination, row);
            text.truncate(RELINK_SUCCESS.len());
        }
    }
    let text = ellipsize(text, usize::from(field.width));
    frame.render_widget(Paragraph::new(text), field);
}

fn draw_browser(frame: &mut Frame<'_>, browser: &Browser, view: &View, hits: &mut mouse::HitMap) {
    let screen = frame.area();
    if screen.width < 12 || screen.height < 4 {
        frame.render_widget(Paragraph::new("tracr: enlarge terminal"), screen);
        return;
    }
    let shell = workspace_shell_rect(screen);
    crate::modal::clear_popup(frame, shell);
    let edge = Style::default().fg(Color::Cyan);
    frame.render_widget(
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(edge),
        shell,
    );
    let area = workspace_content(screen);
    let tab_edge = Rect::new(area.x, shell.y, area.width, 1);
    let path_area = draw_workspace_tabs(frame, tab_edge, view, hits);
    let projects = (view.chooser_open() && view.project_filter.active())
        .then(|| browser.project_results(&view.project_filter.query));
    let path = if let Some(rows) = &projects {
        view.project_filter
            .index(rows)
            .map(|i| rows[i].root.as_path())
    } else if view.chooser_open() {
        match &browser.folder {
            FolderFilter::Path(path) => Some(path.as_path()),
            _ => None,
        }
    } else {
        view.workspace
            .active
            .as_ref()
            .map(|workspace| workspace.root.as_path())
    };
    if let Some(path) = path {
        frame.render_widget(
            Paragraph::new(path_suffix(path, usize::from(path_area.width)))
                .right_aligned()
                .style(edge),
            path_area,
        );
    }
    draw_workspace_footer(frame, shell, browser, view, hits);
    if view.workspace.receiving() || area.is_empty() {
        return;
    }
    let panels = panel_layout(
        area,
        screen.height,
        view,
        browser,
        selected_git_repository(browser).is_some(),
    );
    if let Some(area) = panels.details {
        hits.add(area, mouse::Target::GitDetails);
        let block = if let Some(pane) = &view.working_changes {
            let path = pane.header_path(area.width);
            let right_width =
                usize::from(area.width).saturating_sub(Line::from(path.as_str()).width() + 7);
            let title = ellipsize(working_changes::TITLE.to_owned(), right_width);
            git_pane_header(&path, view.git_details_focused)
                .title_top(Line::from(format!(" {title} ")).right_aligned())
        } else {
            git_pane_header("Commit information", view.git_details_focused)
        }
        .borders(Borders::LEFT)
        .border_style(edge)
        .padding(GIT_DETAILS_PADDING);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if let Some(pane) = &view.working_changes {
            pane.draw(frame, inner, view.git_details_focused, hits);
        } else if let Some(info) = &view.git_details {
            let controls = crate::modal::collect_controls(|| {
                info.draw_panel_with_hints(
                    frame,
                    inner,
                    view.git_details_focused,
                    &|s| view.bindings.details_footer(s),
                    hits,
                )
            });
            for (rect, c) in controls {
                if let crate::modal::Control::Scroll(m) = c {
                    hits.surface(rect, mouse::Surface::Details, m);
                }
            }
        } else {
            crate::commit_info::draw_placeholder(frame, inner, "Select a commit to view details");
        }
    }
    let git_area = panels.git;
    let expanded = panels.git_history_area().is_some();
    if let Some(git_area) = git_area {
        hits.add(git_area, mouse::Target::GitPane);
        if selected_git_repository(browser).is_none() {
            frame.render_widget(
                Paragraph::new(if view.can_open_git() {
                    "Loading Git history…"
                } else {
                    "No Git repository for this directory."
                })
                .block(git_pane_header("Git Worktrees", view.git_focus)),
                git_area,
            );
        } else if expanded && git_preview_pending(browser, view) {
            draw_git_preview(frame, git_area, view, &browser.folder);
        } else if expanded && view.git_navigation_error {
            frame.render_widget(
                Paragraph::new(
                    view.history
                        .notice()
                        .unwrap_or_else(|| "Loading Git history…".into()),
                )
                .block(git_pane_header(
                    "Git Worktrees",
                    view.git_focus && !view.git_details_focused,
                )),
                git_area,
            );
        } else if expanded {
            use crate::git_sessions::Row;
            let inner =
                git_pane_header("Git Worktrees", view.git_focus && !view.git_details_focused)
                    .inner(git_area);
            let height = usize::from(inner.height);
            view.history.page.set(height.max(1));
            let mut presentation = view.git_sessions.borrow_mut();
            let (width, mut range) = presentation.fit(
                browser,
                &view.history,
                || view.stop_rows.sessions(),
                usize::from(inner.width.saturating_sub(2)),
                height,
            );
            let scrolling = presentation.rows.len() > range.len();
            let manual = view.mouse_scroll.get(mouse::Surface::Git);
            let visible = height;
            if let Some(top) = manual {
                let start = top.min(presentation.rows.len().saturating_sub(visible));
                range = start..(start + visible).min(presentation.rows.len());
            }
            let commits_above = presentation.commits_above(range.start);
            let cursor = presentation.cursor();
            let selected = cursor.saturating_sub(range.start);
            let selection_background = view.terminal_background.map(|background| {
                if let Some(Row::Graph(index)) = presentation.rows.get(cursor)
                    && let Some(Color::Rgb(r, g, b)) =
                        view.history.row_background(&view.history.rows[*index])
                {
                    [r, g, b]
                } else {
                    background
                }
            });
            // Commit subjects, session annotations, and labels in very narrow panes can pan.
            let requested = view.history.horizontal.get();
            view.history.clamp_horizontal(width);
            let working_changes_spans = |anchor, label: &str, checkout: &Path| {
                let mut spans = view.history.working_changes_spans(anchor, label);
                if let Some(Ok(counts)) = browser.worktree_status.get(checkout) {
                    let files = counts.files;
                    let unit = if files == 1 { "file" } else { "files" };
                    spans.push(Span::styled(
                        format!(" · {files} {unit}"),
                        Style::default().fg(crate::git_render::WORKING_CHANGES_COLOR),
                    ));
                }
                spans
            };
            let annotation_max = presentation
                .rows
                .iter()
                .filter_map(|row| match row {
                    Row::WorkingChanges {
                        anchor,
                        label,
                        checkout,
                        ..
                    } => Some(
                        Line::from(working_changes_spans(*anchor, label, checkout))
                            .width()
                            .saturating_sub(width),
                    ),
                    Row::References { line, .. } => Some(
                        view.history
                            .reference_line_width(line)
                            .saturating_sub(width),
                    ),
                    Row::Session {
                        anchor,
                        annotation,
                        connector,
                        heading,
                        ..
                    } => Some(
                        git_session_spans(
                            browser,
                            view,
                            (*anchor, *connector),
                            &presentation.annotations[*annotation],
                            presentation.tree_prefix(*annotation),
                            heading.is_some(),
                            width,
                        )
                        .iter()
                        .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
                        .sum::<usize>()
                        .saturating_sub(width),
                    ),
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            view.history.horizontal.set(
                view.history
                    .horizontal
                    .get()
                    .max(requested.min(annotation_max)),
            );
            let offset = view.history.horizontal.get();
            let mut activity = Vec::new();
            let items: Vec<_> = presentation.rows[range.clone()]
                .iter()
                .enumerate()
                .map(|(index, row)| {
                    let spans = match row {
                        Row::Graph(i) => view.history.row_spans(&view.history.rows[*i]),
                        Row::WorkingChanges {
                            anchor,
                            label,
                            checkout,
                            ..
                        } => working_changes_spans(*anchor, label, checkout),
                        Row::References { anchor, line, .. } => {
                            let mut spans = view.history.continuation_spans(*anchor);
                            spans.extend(line.spans.iter().map(|span| {
                                if span.content == "⑂"
                                    && span.style.fg == Some(crate::activity_animation::LAVENDER)
                                {
                                    pulsing_indicator(view, "⑂")
                                } else {
                                    span.clone()
                                }
                            }));
                            spans
                        }
                        Row::Session {
                            anchor,
                            annotation,
                            connector,
                            heading,
                            ..
                        } => git_session_spans(
                            browser,
                            view,
                            (*anchor, *connector),
                            &presentation.annotations[*annotation],
                            presentation.tree_prefix(*annotation),
                            heading.is_some(),
                            width,
                        ),
                    };
                    // References carry the activity style assigned by branch status.
                    let animated = match row {
                        Row::References { .. } => view.activity_animation.enabled(),
                        Row::Session { annotation, .. } => view
                            .activity_animation
                            .supports(presentation.annotations[*annotation].status),
                        Row::Graph(_) | Row::WorkingChanges { .. } => false,
                    };
                    if animated {
                        activity.push((index, Line::from(spans.clone())));
                    }
                    let item = ListItem::new(graph_viewport(spans, offset, width));
                    let background = match row {
                        Row::Graph(i) => view.history.row_background(&view.history.rows[*i]),
                        _ => None,
                    };
                    if let Some(background) = background {
                        item.style(Style::default().bg(background))
                    } else {
                        item
                    }
                })
                .collect();
            let mut state = ListState::default().with_selected(
                (manual.is_none() || range.contains(&presentation.cursor())).then_some(selected),
            );
            let more_below = range.end < presentation.rows.len()
                || (!view.history.exhausted && !presentation.rows.is_empty());
            let history_block = git_history_block(
                git_area,
                view.git_focus && !view.git_details_focused,
                commits_above,
                range.start > 0,
                more_below,
            )
            .padding(Padding::new(0, u16::from(scrolling), 0, 0));
            let body = history_block.inner(git_area);
            frame.render_stateful_widget(
                List::new(items)
                    .block(history_block)
                    .highlight_symbol("> ")
                    .highlight_style(selection_style(
                        view.context() == 2
                            && !view.git_details_focused
                            && !view.workspace_actions_focused(),
                        selection_background,
                    )),
                git_area,
                &mut state,
            );
            if let Some(repo) = view.history.repository() {
                for (y, row) in presentation.rows[range.clone()]
                    .iter()
                    .skip(state.offset())
                    .take(body.height.into())
                    .enumerate()
                {
                    if let Row::Session { annotation, .. } = row
                        && state.selected() != Some(y + state.offset())
                        && view
                            .terminals
                            .borrow()
                            .session_location(&presentation.annotations[*annotation].session.key)
                            == SessionLocation::Here
                    {
                        view.open_highlight.row.set(Some(Rect::new(
                            body.x,
                            body.y + y as u16,
                            body.width,
                            1,
                        )));
                    }
                    if let Some((key, row_offset)) = presentation.mouse_key(row, &view.history) {
                        let target = mouse::Target::Git(repo.clone(), key, row_offset);
                        hits.row(body, y, 1, target.clone());
                        if let Row::Session {
                            anchor,
                            annotation,
                            connector,
                            ..
                        } = row
                            && presentation.annotations[*annotation].family.group.count > 0
                        {
                            let column: usize = view
                                .history
                                .session_spans(*anchor, *connector)
                                .iter()
                                .map(Span::width)
                                .sum();
                            if let Some(column) =
                                column.checked_sub(offset).filter(|&column| column < width)
                            {
                                let marker = if state.selected().is_some() { 2 } else { 0 };
                                hits.add(
                                    Rect::new(
                                        body.x + marker + column as u16,
                                        body.y + y as u16,
                                        1,
                                        1,
                                    ),
                                    mouse::Target::Subagents(Box::new(target)),
                                );
                            }
                        }
                    }
                }
            }
            for (index, line) in activity {
                if let Some(y) = index.checked_sub(state.offset()).filter(|&y| y < height) {
                    view.activity_animation.mark(
                        &line,
                        Rect::new(inner.x + 2, inner.y + y as u16, width as u16, 1),
                        offset,
                        range.start + index,
                    );
                }
            }
            if !view.history.loading() && view.history.error.is_none() {
                cache_git_preview(frame, git_area, view, &browser.folder);
            }
            hits.bar(
                frame,
                mouse::ListViewport::new(
                    inner,
                    scrollbar::border_track(git_area, inner),
                    mouse::Surface::Git,
                ),
                presentation.rows.len(),
                visible,
                range.start + state.offset(),
            );
        } else {
            draw_rail(frame, git_area, panels.mode, " Git Worktrees ");
        }
    }
    if let Some(area) = panels.folders {
        if view.folders_hidden {
            let title = folder_title(browser, area.width.saturating_sub(2));
            hits.add(area, mouse::Target::FolderPane);
            draw_rail(frame, area, panels.mode, &format!(" {title} "));
        } else if let Some(rows) = projects {
            project_filter::draw(frame, area, &rows, view, hits);
        } else {
            draw_pane_targets(frame, area, 0, browser, view, hits);
        }
    }
    if let Some(area) = panels.sessions {
        draw_workspace_sessions(frame, area, browser, view, hits);
    }
    if let (Some(left), Some(right)) = (panels.git, panels.details) {
        hits.add(
            Rect::new(right.x, right.y, 1, right.height),
            mouse::Target::Divider(left.union(right)),
        );
    }
}

fn draw_modal(
    frame: &mut Frame<'_>,
    browser: &Browser,
    view: &View,
    modal: Modal<'_>,
    hits: &mut mouse::HitMap,
) {
    let hint = |s: &str| view.bindings.footer(browser, view, s);
    match modal {
        Modal::Bindings(editor) => editor.draw(frame, &view.bindings, hits),
        Modal::CheckoutSetup => {
            if let Some(owner) = view.checkout_preview.checkout_owner() {
                let title = owner
                    .key
                    .as_ref()
                    .and_then(|key| browser.session_record(key))
                    .map_or_else(
                        || owner.folder.display().to_string(),
                        |session| session.title.clone(),
                    );
                view.checkout_preview.draw_review_dialog(
                    frame,
                    &title,
                    view.checkout_preview.checkout_branch(browser),
                    &hint,
                );
            } else {
                view.checkout_preview.draw_dialog(frame, &hint);
            }
        }
        Modal::PreparingResume => {
            let inner = crate::modal::shell(frame, "Preparing resume", 42, 5);
            frame.render_widget(Paragraph::new("Esc cancels"), inner);
        }
        Modal::CheckoutReview => {
            if let Some(root) = view.checkout_preview.checkout_root() {
                view.activity_animation.note_indicator();
                view.checkout_preview.draw_review(
                    frame,
                    &root.display().to_string(),
                    view.checkout_preview.checkout_branch(browser),
                );
            }
        }
        Modal::TerminalRecovery(dialog) => dialog.draw_with_hints(frame, &hint),
        Modal::Error(dialog) => {
            dialog.draw_with_animation(frame, None, &|s| view.bindings.footer(browser, view, s))
        }
        Modal::SessionRelease(modal) => modal.draw_with_hints(frame, &hint),
        Modal::SessionJumpFailure(failure) => failure.draw(frame),
        Modal::OpenSessions(picker) => picker.draw(frame, browser, view, hits),
        Modal::SessionRecovery(picker) => picker.draw(frame, browser, view, hits),
        Modal::Discard(modal) => modal.draw_with_hints(frame, &hint),
        Modal::WorktreeCreate(modal) => modal.draw_with_hints(frame, &hint),
        Modal::FolderMove(modal) => {
            modal.draw_with_hints(frame, browser, &hint, view.terminal_background, hits)
        }
        Modal::CommitInfo(info) => {
            info.draw_with_hints(frame, &|s| view.bindings.footer(browser, view, s), hits)
        }
        Modal::WorkingChanges(changes) => changes.draw(frame, &hint),
        Modal::SessionInfo(info) => {
            info.dialog
                .draw_with_animation(frame, Some(&view.activity_animation), &|s| {
                    view.bindings.footer(browser, view, s)
                })
        }
        Modal::Relink(modal) => draw_relink(frame, browser, view, modal, hits),
        Modal::Search => draw_search(frame, browser, view, hits),
        Modal::ChooseFolder(destination) => render_picker(
            frame,
            &destination.picker,
            &destination.input,
            PickerText {
                title: "Choose folder",
                heading: "New session",
                old: "",
                field: "Destination folder",
                busy: false,
                error: None,
                sidebar: None,
            },
            view.terminal_background,
            hits,
        ),
        Modal::Harness(selected) => draw_source_picker(frame, browser, view, selected, hits),
        Modal::Help => draw_help(frame, browser, view, hits),
        Modal::WorktreePicker(picker) => {
            draw_worktree_picker(frame, picker, view.terminal_background, hits)
        }
        Modal::ProjectTranscripts(picker) => picker.draw(frame, view.terminal_background, hits),
        Modal::TranscriptDraft(draft) => draft.draw(frame),
    }
}

const STOP_SESSION_SHORTCUT: &str = "Del / x / Shift+U";

#[derive(Default)]
pub struct OpenSessionPicker {
    history: session_history::Section,
    feedback_heights: std::cell::RefCell<BTreeMap<crate::domain::SessionKey, usize>>,
    age_deadline: std::cell::Cell<Option<std::time::Instant>>,
    offset: std::cell::Cell<usize>,
    selected: Option<crate::domain::SessionKey>,
    page: std::cell::Cell<usize>,
}

struct OpenSessionRow {
    session: crate::domain::SessionSummary,
    status: crate::domain::RuntimeStatus,
    depth: usize,
    is_open: bool,
    last_input: Option<i64>,
    first_in_project: bool,
    inherits_worktree: bool,
}

impl OpenSessionPicker {
    #[cfg(test)]
    fn rows(browser: &Browser) -> Vec<OpenSessionRow> {
        activity::rows(browser, &Default::default())
    }

    fn selection(&self, rows: &[OpenSessionRow]) -> usize {
        rows.iter()
            .position(|row| Some(&row.session.key) == self.selected.as_ref())
            .unwrap_or(0)
    }

    fn navigate(&self, rows: &[OpenSessionRow], index: usize, key: KeyEvent) -> usize {
        if key.modifiers == KeyModifiers::CONTROL && !rows.is_empty() {
            match key.code {
                KeyCode::Down => {
                    return rows
                        .iter()
                        .enumerate()
                        .skip(index + 1)
                        .find(|(_, row)| row.first_in_project)
                        .map_or(index, |(i, _)| i);
                }
                KeyCode::Up => {
                    let start = rows[..=index]
                        .iter()
                        .rposition(|row| row.first_in_project)
                        .unwrap_or(0);
                    return rows[..start]
                        .iter()
                        .rposition(|row| row.first_in_project)
                        .unwrap_or(index);
                }
                _ => {}
            }
        }
        let code = key.code;
        if !matches!(code, KeyCode::PageUp | KeyCode::PageDown) || rows.is_empty() {
            return list_index(code, index, rows.len(), self.page.get());
        }
        // Page by visible lines, including the folder headings between sessions.
        let mut line = 0;
        let heights = self.feedback_heights.borrow();
        let positions: Vec<_> = rows
            .iter()
            .map(|row| {
                line += usize::from(row.first_in_project);
                let start = line;
                line += heights.get(&row.session.key).copied().unwrap_or(1);
                start
            })
            .collect();
        let target = list_index(code, positions[index], line, self.page.get());
        if code == KeyCode::PageDown {
            positions
                .partition_point(|position| *position < target)
                .min(rows.len() - 1)
        } else {
            positions
                .partition_point(|position| *position <= target)
                .saturating_sub(1)
        }
    }

    fn draw(
        &self,
        frame: &mut Frame<'_>,
        browser: &Browser,
        view: &View,
        hits: &mut mouse::HitMap,
    ) {
        let rows = activity::rows(browser, &view.stop_rows);
        let selected = self.selection(&rows);
        let history = view.terminals.borrow().session_history();
        let extra = self.history.height(history.len());
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        self.age_deadline.set(
            rows.iter()
                .filter_map(|row| row.last_input)
                .map(|time| age_delay(time, now))
                .min()
                .map(|seconds| std::time::Instant::now() + Duration::from_secs(seconds)),
        );
        let open_count = rows.iter().filter(|row| row.is_open).count();
        let depths: Vec<_> = rows.iter().map(|row| row.depth).collect();
        let prefixes = crate::subagents::activity_tree_prefixes(&depths);
        let estimated_width = usize::from(frame.area().width.min(78).saturating_sub(8));
        let line_count = rows
            .iter()
            .zip(&prefixes)
            .map(|(row, prefix)| {
                usize::from(row.first_in_project)
                    + view.stop_rows.get(&row.session.key).map_or(1, |feedback| {
                        feedback
                            .lines(
                                vec![Span::raw(format!("   {prefix}  "))],
                                &safe_text(&row.session.title),
                                estimated_width,
                            )
                            .len()
                    })
            })
            .sum::<usize>();
        let status = view
            .stop_status()
            .map(|message| Paragraph::new(safe_text(message)).wrap(Wrap { trim: false }));
        let status_lines = status.as_ref().map_or(0, |p| {
            p.line_count(frame.area().width.min(78).saturating_sub(4).max(1)) as u16
        });
        let size = u16::try_from(line_count + usize::from(!rows.is_empty()))
            .unwrap_or(u16::MAX)
            .saturating_add(5)
            .saturating_add(status_lines)
            .saturating_add(extra);
        let title = format!("Activity panel ({open_count})");
        let body = crate::modal::shell(frame, &title, 78, size.clamp(5, 100));
        let shortcut = view.bindings.hint("actions.open", "?");
        let hints = Paragraph::new(if shortcut.is_empty() {
            String::new()
        } else {
            format!("{shortcut} → Actions")
        })
        .wrap(Wrap { trim: true });
        let reserved = if extra > 0 { 4 } else { 1 };
        let footer = hints
            .line_count(body.width)
            .min(usize::from(body.height.saturating_sub(reserved))) as u16;
        let actions = u16::from(body.height > footer + reserved);
        let status_height =
            status_lines.min(body.height.saturating_sub(footer + actions + reserved));
        let available = body.height.saturating_sub(footer + actions + status_height);
        // At four lines the divider replaces the project heading, keeping both rows visible.
        let divider = u16::from(extra > 0 && available >= 4);
        // When both sections cannot fit, give the focused one the entire list.
        let history_height = if available < 4 {
            if self.history.focused { available } else { 0 }
        } else {
            extra.min((available - 3).max(2))
        };
        let list_area = Rect {
            height: available - history_height - divider,
            ..body
        };
        let history_area = Rect {
            y: list_area.bottom() + divider,
            height: history_height,
            ..body
        };
        if rows.is_empty() {
            frame.render_widget(Paragraph::new("No open sessions"), list_area);
        } else if !list_area.is_empty() {
            let [heading, list_area] = Layout::vertical([
                Constraint::Length(u16::from(list_area.height > 1)),
                Constraint::Min(0),
            ])
            .areas(list_area);
            self.page.set(usize::from(list_area.height));
            let list_area = scrollbar::content_area(list_area, line_count);
            let width = usize::from(list_area.width.saturating_sub(2));
            let heading = Rect::new(
                heading.x.saturating_add(2),
                heading.y,
                width as u16,
                heading.height,
            );
            frame.render_widget(open_session_heading("Project".into(), width), heading);
            let mut items = Vec::with_capacity(line_count);
            let mut targets = Vec::with_capacity(line_count);
            let mut selected_line = 0;
            let mut open_item = None;
            let mut feedback_heights = self.feedback_heights.borrow_mut();
            feedback_heights.clear();
            for ((index, row), prefix) in rows.iter().enumerate().zip(prefixes) {
                if row.first_in_project {
                    let folder = open_session_labels(None, browser, row.session.cwd.as_deref()).1;
                    let folder = if folder.is_empty() {
                        "Unknown folder".to_owned()
                    } else {
                        folder
                    };
                    items.push(ListItem::new(Span::styled(
                        ellipsize(folder, width),
                        Style::default().add_modifier(Modifier::BOLD),
                    )));
                    targets.push(None);
                }
                if index == selected {
                    selected_line = items.len();
                }
                let location = view.terminals.borrow().session_location(&row.session.key);
                if location == SessionLocation::Here && (index != selected || self.history.focused)
                {
                    open_item = Some(items.len());
                }
                let indicator = session_indicator(view, location);
                if let Some(feedback) = view.stop_rows.get(&row.session.key) {
                    let [arrow, gap] = indicator;
                    items.push(ListItem::new(feedback.lines(
                        vec![Span::raw(format!("   {prefix}")), arrow, gap],
                        &safe_text(&row.session.title),
                        width,
                    )));
                } else {
                    items.push(ListItem::new(open_session_line(
                        view, browser, row, prefix, width, now, indicator,
                    )));
                }
                if let Some(item) = items.last().filter(|item| item.height() > 1) {
                    feedback_heights.insert(row.session.key.clone(), item.height());
                }
                targets.push(Some(&row.session.key));
            }
            let track = scrollbar::border_track(body, list_area);
            let lines = scrollbar::ListLines::new(&items);
            let symbol = if self.history.focused { "  " } else { "> " };
            let style = selection_style(!self.history.focused, view.terminal_background);
            if !hits.manual_list(
                frame,
                mouse::ListViewport::new(list_area, track, mouse::Surface::OpenSessions)
                    .with_symbol(symbol),
                &items,
                Some(selected_line),
                style,
                |i| targets[i].cloned().map(mouse::Target::OpenSession),
            ) {
                let offset = if rows[selected].first_in_project {
                    self.offset.get().min(selected_line - 1)
                } else {
                    self.offset.get()
                };
                let mut state = ListState::default()
                    .with_offset(offset)
                    .with_selected(Some(selected_line));
                frame.render_stateful_widget(
                    List::new(items)
                        .highlight_symbol(symbol)
                        .highlight_style(style),
                    list_area,
                    &mut state,
                );
                hits.bar(
                    frame,
                    mouse::ListViewport::new(list_area, track, mouse::Surface::OpenSessions),
                    lines.total(),
                    list_area.height.into(),
                    lines.top(state.offset()),
                );
                self.offset.set(state.offset());
                for (i, key) in targets.iter().enumerate().skip(state.offset()) {
                    let y = lines.top(i) - lines.top(state.offset());
                    if y >= usize::from(list_area.height) {
                        break;
                    }
                    let Some(key) = key else { continue };
                    hits.row(
                        list_area,
                        y,
                        (lines.top(i + 1) - lines.top(i)).min(usize::from(list_area.height) - y),
                        mouse::Target::OpenSession((*key).clone()),
                    );
                }
            }
            if let Some(i) = open_item {
                let top = hits
                    .offsets
                    .get(mouse::Surface::OpenSessions)
                    .map_or(lines.top(self.offset.get()), |top| {
                        top.min(lines.total().saturating_sub(usize::from(list_area.height)))
                    });
                view.open_highlight.list_item(i, &lines, top, list_area);
            }
        }
        if divider > 0 {
            frame.render_widget(
                Block::default()
                    .borders(Borders::TOP)
                    .border_style(Color::Cyan),
                Rect::new(body.x, list_area.bottom(), body.width, divider),
            );
        }
        self.history
            .draw(frame, browser, view, hits, (body, history_area), &history);
        if let Some(status) = status {
            frame.render_widget(
                status,
                Rect::new(body.x, history_area.bottom(), body.width, status_height),
            );
        }
        if actions > 0 {
            let row = Rect::new(body.x, body.bottom() - footer - 1, body.width, 1);
            let stop = if self
                .target(&rows)
                .and_then(|row| view.stop_rows.get(&row.session.key))
                .and_then(|row| row.failure())
                .is_some()
            {
                "Retry"
            } else {
                "Stop"
            };
            let actions =
                ["Close", "Info", stop, "Actions", "Open"].map(|label| crate::modal::Button {
                    action: (),
                    label,
                    enabled: match label {
                        "Close" | "Actions" => true,
                        _ => self.target(&rows).is_some(),
                    },
                    primary: label == "Open",
                });
            let buttons = if row.width >= 50 {
                &actions[..]
            } else {
                &actions[..1]
            };
            crate::modal::buttons(frame, row, buttons, None);
        }
        if footer > 0 {
            frame.render_widget(
                hints,
                Rect {
                    y: body.bottom() - footer,
                    height: footer,
                    ..body
                },
            );
        }
    }
}

fn branch_glyph(view: Option<&View>, status: &crate::git::BranchStatus) -> Span<'static> {
    crate::git_render::branch_glyph(status, |symbol| {
        view.map_or_else(|| Span::raw(symbol), |view| pulsing_indicator(view, symbol))
    })
}

struct SessionCheckout<'a> {
    inventory: &'a crate::git::Repository,
    tree: Option<&'a crate::git::Worktree>,
    current: bool,
}

fn session_checkout<'a>(browser: &'a Browser, cwd: &Path) -> Option<SessionCheckout<'a>> {
    let owner = browser.ownership.get(cwd)?;
    let crate::git_discovery::Outcome::Repository { repository, root } = owner.effective()? else {
        return None;
    };
    let inventory = browser.repositories.get(&repository.common_dir)?;
    let tree = inventory
        .worktrees
        .iter()
        .find(|tree| Some(&tree.path) == root.as_ref());
    let current = !owner.stale()
        && !browser
            .repository_errors
            .contains_key(&repository.common_dir);
    Some(SessionCheckout {
        inventory,
        tree,
        current,
    })
}

impl SessionCheckout<'_> {
    fn branch(&self, view: Option<&View>) -> Line<'static> {
        let mut line = Line::default();
        if let Some(tree) = self.tree
            && let Some(name) = tree
                .branch
                .as_deref()
                .and_then(|name| name.strip_prefix("refs/heads/"))
        {
            if self.current
                && let Some(status) = &tree.branch_status
            {
                line.spans
                    .extend([branch_glyph(view, status), Span::raw(" ")]);
            }
            line.spans.push(Span::raw(safe_text(name)));
        }
        line
    }
}

fn open_session_labels(
    view: Option<&View>,
    browser: &Browser,
    cwd: Option<&Path>,
) -> (Line<'static>, String) {
    let Some(cwd) = cwd else {
        return Default::default();
    };
    let (branch, project) = match session_checkout(browser, cwd) {
        Some(checkout) => (
            clip_folder_line(
                checkout.branch(view),
                OPEN_SESSION_WORKTREE_WIDTH,
                Style::default(),
            ),
            checkout
                .inventory
                .worktrees
                .first()
                .map(|tree| tree.path.as_path()),
        ),
        None => (Line::default(), Some(cwd)),
    };
    let folder = project
        .and_then(Path::file_name)
        .map(|name| safe_text(&name.to_string_lossy()))
        .unwrap_or_default();
    (branch, folder)
}

const OPEN_SESSION_WORKTREE_WIDTH: usize = 16;
const OPEN_SESSION_AGE_WIDTH: usize = 4;
const OPEN_SESSION_GAP: usize = 1;

fn open_session_worktree_end(width: usize) -> Option<usize> {
    const MIN_TITLE_WIDTH: usize = 28;
    let end = width.saturating_sub(OPEN_SESSION_AGE_WIDTH + OPEN_SESSION_GAP);
    (end >= MIN_TITLE_WIDTH + OPEN_SESSION_GAP + OPEN_SESSION_WORKTREE_WIDTH).then_some(end)
}

fn open_session_heading(folder: String, width: usize) -> Line<'static> {
    let mut line = if let Some(end) = open_session_worktree_end(width) {
        let folder = Span::raw(ellipsize(
            folder,
            end - OPEN_SESSION_WORKTREE_WIDTH - OPEN_SESSION_GAP,
        ));
        let label = Span::raw("Worktree");
        let padding = Span::raw(" ".repeat(end - folder.width() - label.width()));
        Line::from(vec![folder, padding, label])
    } else {
        Line::from(ellipsize(folder, width))
    };
    line.style = Style::default().add_modifier(Modifier::BOLD);
    line
}

fn open_session_line(
    view: &View,
    browser: &Browser,
    row: &OpenSessionRow,
    prefix: String,
    width: usize,
    now: i64,
    indicator: [Span<'static>; 2],
) -> Line<'static> {
    let [mut status, title] = conversation_spans(
        git_session_status_span(view, browser.display_status(&row.session.key, row.status)),
        &safe_text(&row.session.title),
        0,
    );
    if !row.is_open && row.status == crate::domain::RuntimeStatus::Unknown {
        status.content = "  Status unknown".into();
    }
    let [marker, gap] = indicator;
    let line = Line::from(vec![
        Span::raw("   "),
        Span::raw(prefix),
        marker,
        gap,
        status,
        title,
    ]);
    let age = row.last_input.map_or_else(
        || "—".into(),
        |time| compact_elapsed(now.saturating_sub(time)),
    );
    session_columns(line, width, Some(age), || {
        if row.inherits_worktree {
            Line::default()
        } else {
            open_session_labels(Some(view), browser, row.session.cwd.as_deref()).0
        }
    })
}

fn session_title_column_width(width: usize) -> usize {
    let metadata = OPEN_SESSION_AGE_WIDTH + OPEN_SESSION_GAP;
    if open_session_worktree_end(width).is_some() {
        width.saturating_sub(metadata + OPEN_SESSION_WORKTREE_WIDTH + OPEN_SESSION_GAP)
    } else {
        width.saturating_sub(metadata)
    }
}

fn session_columns(
    line: Line<'static>,
    width: usize,
    age: Option<String>,
    branch: impl FnOnce() -> Line<'static>,
) -> Line<'static> {
    let Some(age) = age else {
        return clip_folder_line(line, width, Style::default());
    };
    let age = ellipsize(age, OPEN_SESSION_AGE_WIDTH.min(width));
    if width <= OPEN_SESSION_AGE_WIDTH + OPEN_SESSION_GAP {
        return Line::from(format!("{age:>width$}"));
    }
    let mut title_width = session_title_column_width(width);
    let branch = open_session_worktree_end(width).map(|_| {
        let spare = title_width.saturating_sub(line.width());
        let branch = clip_folder_line(
            branch(),
            OPEN_SESSION_WORKTREE_WIDTH + spare,
            Style::default(),
        );
        title_width -= branch.width().saturating_sub(OPEN_SESSION_WORKTREE_WIDTH);
        branch
    });
    let mut line = clip_folder_line(line, title_width, Style::default());
    line.spans.push(Span::raw(
        " ".repeat(title_width - line.width() + OPEN_SESSION_GAP),
    ));
    if let Some(branch) = branch {
        line.spans.push(Span::raw(
            " ".repeat(OPEN_SESSION_WORKTREE_WIDTH.saturating_sub(branch.width())),
        ));
        line.spans.extend(branch.spans);
        line.spans.push(Span::raw(" "));
    }
    line.spans.push(Span::styled(
        format!("{age:>OPEN_SESSION_AGE_WIDTH$}"),
        Style::default().add_modifier(Modifier::DIM),
    ));
    line
}

fn draw_worktree_picker(
    frame: &mut Frame<'_>,
    picker: &WorktreePicker,
    terminal_background: Option<[u8; 3]>,
    hits: &mut mouse::HitMap,
) {
    let area = frame.area();
    if area.width < 12 || area.height < 4 {
        picker.page_size.set(0);
        frame.render_widget(Clear, area);
        frame.render_widget(Paragraph::new("tracr: enlarge terminal"), area);
        return;
    }
    let popup = Rect::new(
        area.x + 1,
        area.y + 1,
        area.width.saturating_sub(2),
        area.height.saturating_sub(2).min(16),
    );
    picker
        .page_size
        .set(usize::from(popup.height.saturating_sub(2)) / 2);
    let items: Vec<_> = picker
        .matches
        .iter()
        .map(|w| {
            let branch = w
                .branch
                .as_deref()
                .map(|b| b.trim_start_matches("refs/heads/"))
                .unwrap_or("detached");
            ListItem::new(vec![
                Line::from(safe_text(branch)),
                Line::from(safe_text(&w.path.display().to_string())),
            ])
        })
        .collect();
    crate::modal::clear_popup(frame, popup);
    let lines = scrollbar::ListLines::new(&items);
    let mut state = ListState::default()
        .with_offset(picker.offset.get())
        .with_selected(Some(picker.selected));
    let body = block("", true).inner(popup);
    let content = Rect {
        width: body.width.saturating_sub(1),
        ..body
    };
    let title = match &picker.purpose {
        WorktreePurpose::Commit(_) => "Choose worktree — ↑/↓ · Enter selects · Esc cancels".into(),
        WorktreePurpose::ProjectSession(name) => {
            format!("New session in {} — choose worktree", safe_text(name))
        }
        WorktreePurpose::ContinueTranscript(_) => "Continue transcript — choose worktree".into(),
    };
    let manual = hits.offsets.get(mouse::Surface::Worktrees).is_some();
    if manual {
        frame.render_widget(block(title.as_str(), true), popup);
    }
    if !hits.manual_list(
        frame,
        mouse::ListViewport::new(
            content,
            scrollbar::inside_border_track(popup, body),
            mouse::Surface::Worktrees,
        ),
        &items,
        Some(picker.selected),
        selection_style(true, terminal_background),
        |i| Some(mouse::Target::Worktree(picker.matches[i].path.clone())),
    ) {
        frame.render_stateful_widget(
            List::new(items)
                .block(block(title.as_str(), true).padding(ratatui::widgets::Padding::right(1)))
                .highlight_symbol("> ")
                .highlight_style(selection_style(true, terminal_background)),
            popup,
            &mut state,
        );
        picker.offset.set(state.offset());
        let body = block("", true).inner(popup);
        for (i, w) in picker
            .matches
            .iter()
            .skip(state.offset())
            .take(usize::from(body.height) / 2)
            .enumerate()
        {
            hits.row(
                Rect {
                    width: body.width.saturating_sub(1),
                    ..body
                },
                i * 2,
                2,
                mouse::Target::Worktree(w.path.clone()),
            );
        }
        hits.bar(
            frame,
            mouse::ListViewport::new(
                content,
                scrollbar::inside_border_track(popup, body),
                mouse::Surface::Worktrees,
            ),
            lines.total(),
            usize::from(body.height),
            lines.top(state.offset()),
        );
    }
    if popup.width >= 12 {
        let row = Rect::new(popup.x + 1, popup.bottom() - 1, popup.width - 2, 1);
        crate::modal::buttons(
            frame,
            row,
            &[crate::modal::Button {
                action: (),
                label: "Close",
                enabled: true,
                primary: false,
            }],
            None,
        );
    }
}

fn draw_source_picker(
    frame: &mut Frame<'_>,
    browser: &Browser,
    view: &View,
    selected: usize,
    hits: &mut mouse::HitMap,
) {
    let title = if view.new_session_dialog {
        "New session"
    } else {
        "Choose session configuration"
    };
    let inner = crate::modal::shell(frame, title, 76, 18);
    let mut regions = crate::modal::regions(inner);
    if view.new_session_dialog {
        if let Some(folder) = &view.creation_folder {
            let path = Paragraph::new(format!(
                "Folder: {}",
                safe_text(&folder.display().to_string())
            ))
            .wrap(Wrap { trim: false });
            let height = path.line_count(regions.body.width) as u16;
            let [header, list] = Layout::vertical([Constraint::Length(height), Constraint::Min(1)])
                .areas(regions.body);
            frame.render_widget(path, header);
            regions.body = list;
        }
        if let Some(error) = &view.message {
            frame.render_widget(
                Paragraph::new(error.as_str()).wrap(Wrap { trim: false }),
                regions.status,
            );
        }
    }
    use crate::modal::Button;
    let buttons = [
        Button {
            action: (),
            label: "Cancel",
            enabled: true,
            primary: false,
        },
        Button {
            action: (),
            label: if view.pending_worktree_target.is_some() {
                "Continue"
            } else {
                "Create session"
            },
            enabled: !creation_sources(browser).is_empty(),
            primary: true,
        },
        Button {
            action: (),
            label: "Choose folder…",
            enabled: true,
            primary: false,
        },
    ];
    crate::modal::buttons(
        frame,
        regions.actions,
        if view.new_session_dialog {
            &buttons
        } else {
            &buttons[..2]
        },
        view.source_control.checked_sub(1),
    );
    frame.render_widget(
        Paragraph::new(view.bindings.footer(
            browser,
            view,
            "↑/↓ select · Enter creates · Esc cancels",
        )),
        regions.hints,
    );
    view.source_page_size.set(usize::from(regions.body.height));
    let items: Vec<_> = creation_sources(browser)
        .iter()
        .map(|&i| ListItem::new(safe_text(&browser.specs[i].label())))
        .collect();
    let total = items.len();
    let body = scrollbar::content_area(regions.body, total);
    let mut state = ListState::default()
        .with_offset(view.source_offset.get())
        .with_selected(Some(selected));
    let source_ids = creation_sources(browser);

    if !hits.manual_list(
        frame,
        mouse::ListViewport::new(
            body,
            scrollbar::border_track(regions.body, body),
            mouse::Surface::Source,
        ),
        &items,
        Some(selected),
        selection_style(view.source_control == 0, view.terminal_background),
        |i| Some(mouse::Target::Source(source_ids[i])),
    ) {
        frame.render_stateful_widget(
            List::new(items)
                .highlight_symbol("> ")
                .highlight_style(selection_style(
                    view.source_control == 0,
                    view.terminal_background,
                )),
            body,
            &mut state,
        );
        view.source_offset.set(state.offset());
        for (y, i) in creation_sources(browser)
            .into_iter()
            .skip(state.offset())
            .take(body.height.into())
            .enumerate()
        {
            hits.row(body, y, 1, mouse::Target::Source(i));
        }
        if body.width < regions.body.width {
            hits.bar(
                frame,
                mouse::ListViewport::new(
                    body,
                    scrollbar::border_track(regions.body, body),
                    mouse::Surface::Source,
                ),
                total,
                usize::from(body.height),
                state.offset(),
            );
        }
    }
}

fn draw_relink(
    frame: &mut Frame<'_>,
    browser: &Browser,
    view: &View,
    modal: &RelinkModal,
    hits: &mut mouse::HitMap,
) {
    if !modal.busy && !modal.reviewing() && modal.picker.is_some() {
        draw_path_picker(frame, modal, view.terminal_background, hits);
        return;
    }
    let source = browser.specs.iter()
        .find(|spec| matches!(spec, crate::browser::SourceSpec::Codex {source,..} if source.id == modal.session.key.source_id))
        .map(|spec| spec.label())
        .unwrap_or_else(|| modal.session.key.source_id.0.clone());
    let mut text = if let Some(plan) = &modal.family {
        format!(
            "Source: {}\n\n{}",
            safe_text(&source),
            plan.review_text()
                .lines()
                .map(safe_text)
                .collect::<Vec<_>>()
                .join("\n")
        )
    } else {
        format!(
            "{}\nSource: {}\nFrom: {}\nArchived: {}\n\nDestination: {}\n\n",
            safe_text(&modal.session.title),
            safe_text(&source),
            safe_text(
                &modal
                    .session
                    .cwd
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            ),
            modal.session.archived,
            safe_text(&modal.input)
        )
    };
    if let Some(client) = &modal.standalone {
        text.push_str(&client.description());
    }
    if let Some(preview) = &modal.preview {
        text.push_str(&format!(
            "Permissions: {}\nOther session settings are preserved.\nOnly this session changes folders.{}\nDetached idle sessions are released automatically after confirmation.\nIdle describes agent activity; background commands may still block moving.\n\n",
            preview.profile.label(),
            if preview.transcript.is_none() {
                " Project files stay where they are."
            } else {
                ""
            }
        ));
        if let Some(transcript) = &preview.transcript {
            text.push_str(&safe_text(&transcript.description()));
            text.push_str("\n\n");
        }
    }
    if modal.fork {
        text.push_str(
            "Create a new conversation with this session's history in the selected checkout.",
        );
    }
    let controls = if modal.busy {
        modal
            .error
            .as_deref()
            .unwrap_or("Checking native state… Please wait.")
    } else if modal.standalone.is_some() {
        "Tab selects • Enter activates • Esc back"
    } else if modal.can_go_back() {
        "Enter confirms • Esc back"
    } else if modal.reviewing() {
        "Enter confirms • Esc cancels"
    } else {
        "Type an existing folder • Enter previews • Esc cancels"
    };
    if let Some(error) = modal.error.as_ref().filter(|_| !modal.busy) {
        text.push_str(&format!("\n\n{}", safe_text(error)));
    }
    let inner = crate::modal::shell(
        frame,
        if modal.fork {
            "Fork into worktree"
        } else if modal.recovery {
            "Inspect/recover relocation"
        } else {
            "Move session"
        },
        84,
        28,
    );
    let regions = crate::modal::regions(inner);
    view.relink_scroll_limit.set(crate::modal::body(
        frame,
        regions.body,
        text,
        view.relink_scroll,
    ));
    frame.render_widget(
        Paragraph::new(controls).wrap(Wrap { trim: false }),
        regions.status,
    );
    modal_actions(
        frame,
        regions.actions,
        if modal.can_go_back() {
            "Back"
        } else {
            "Cancel"
        },
        if modal.fork {
            "Fork session"
        } else if modal.standalone.is_some() {
            "Close standalone client"
        } else if modal.family.is_some() {
            if modal.recovery {
                "Resume relink"
            } else {
                "Stop and relink"
            }
        } else if modal.recovery {
            "Continue recovery"
        } else {
            "Move session"
        },
        if view.relink_back { 1 } else { 2 },
        !modal.busy,
        !modal.executing,
    );
}

fn modal_actions(
    frame: &mut Frame<'_>,
    area: Rect,
    secondary: &'static str,
    primary: &'static str,
    focus: usize,
    enabled: bool,
    cancellable: bool,
) {
    use crate::modal::Button;
    crate::modal::buttons(
        frame,
        area,
        &[
            Button {
                action: 0,
                label: secondary,
                enabled: cancellable,
                primary: false,
            },
            Button {
                action: 1,
                label: primary,
                enabled,
                primary: true,
            },
        ],
        focus.checked_sub(1),
    );
}

fn draw_path_picker(
    frame: &mut Frame<'_>,
    modal: &RelinkModal,
    terminal_background: Option<[u8; 3]>,
    hits: &mut mouse::HitMap,
) {
    render_picker(
        frame,
        modal.picker.as_ref().expect("path picker"),
        &modal.input,
        PickerText {
            title: if modal.fork {
                "Fork into worktree"
            } else {
                "Move session"
            },
            heading: &modal.session.title,
            old: &modal
                .session
                .cwd
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            field: if modal.fork {
                "New folder"
            } else {
                "Enter path"
            },
            busy: modal.busy,
            error: modal.error.as_deref(),
            sidebar: None,
        },
        terminal_background,
        hits,
    );
}
pub(crate) struct PickerText<'a> {
    pub title: &'a str,
    pub heading: &'a str,
    pub old: &'a str,
    pub field: &'a str,
    pub busy: bool,
    pub error: Option<&'a str>,
    pub sidebar: Option<(&'a [Line<'static>], u16, &'a std::cell::Cell<u16>)>,
}
pub(crate) fn render_picker(
    frame: &mut Frame<'_>,
    picker: &crate::path_picker::Picker,
    input: &str,
    text: PickerText<'_>,
    terminal_background: Option<[u8; 3]>,
    hits: &mut mouse::HitMap,
) {
    let inner = crate::modal::shell(
        frame,
        text.title,
        if text.sidebar.is_some() { 120 } else { 84 },
        30,
    );
    if inner.height < 10 {
        picker.page.borrow_mut().clear();
        if let Some(worktrees) = &picker.worktrees {
            worktrees.page.borrow_mut().clear();
        }
        frame.render_widget(
            Paragraph::new("Enlarge terminal to choose a folder. Esc cancels."),
            inner,
        );
        return;
    }
    let heading = if text.old.is_empty() {
        safe_text(text.heading)
    } else if picker.is_folder_move() {
        format!(
            "Previous folder: {}\n{}",
            safe_text(text.old),
            safe_text(text.heading)
        )
    } else {
        format!(
            "{}\nPrevious folder: {}",
            safe_text(text.heading),
            safe_text(text.old)
        )
    };
    let heading = Paragraph::new(heading).wrap(Wrap { trim: false });
    let heading_height = heading
        .line_count(inner.width)
        .min(usize::from(inner.height.saturating_sub(8)))
        .max(2) as u16;
    let worktrees = picker.worktrees.as_ref().filter(|w| w.active);
    let session_picker = picker.session_filter().is_some();
    let target = picker.session_target(input);
    let status = if session_picker {
        let path = target
            .as_deref()
            .map(|p| safe_text(&p.display().to_string()))
            .unwrap_or_default();
        let explanation = if text.busy {
            "Checking native state… Esc cancels"
        } else if let Some(error) = text.error {
            error
        } else if picker.focus == 1 && picker.rows.is_empty() {
            "No matching destinations."
        } else {
            ""
        };
        if explanation.is_empty() {
            path
        } else {
            format!("{}\n{path}", safe_text(explanation))
        }
    } else if text.busy {
        "Checking native state… Esc cancels".into()
    } else if let Some(error) = text.error.or(picker.error.as_deref()) {
        safe_text(error)
    } else if picker.loading {
        if worktrees.is_some() {
            "Loading worktrees…".into()
        } else {
            "Loading folders…".into()
        }
    } else {
        if picker.is_folder_move() {
            "End with / to keep the current folder name.".into()
        } else {
            "Tab switch controls · Esc cancel".into()
        }
    };
    let status = Paragraph::new(status).wrap(Wrap { trim: false });
    let status_height = if session_picker {
        status.line_count(inner.width).clamp(
            1,
            usize::from(inner.height.saturating_sub(heading_height + 6).max(1)),
        ) as u16
    } else {
        2
    };
    let parts = Layout::vertical([
        Constraint::Length(heading_height),
        Constraint::Length(3),
        Constraint::Min(1),
        Constraint::Length(status_height),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);
    frame.render_widget(heading, parts[0]);
    crate::modal::text_field(
        frame,
        parts[1],
        text.field,
        input,
        picker.caret,
        picker.focus == 0,
        !text.busy && (!picker.branches_only || picker.session_filter().is_some()),
    );
    let tree_area = if let Some((lines, scroll, limit)) = text.sidebar {
        let regions = if parts[2].width >= 90 {
            Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)])
                .split(parts[2])
        } else {
            Layout::vertical([Constraint::Percentage(55), Constraint::Percentage(45)])
                .split(parts[2])
        };
        let panel = block("Sessions · PgUp/PgDn", false);
        let body = panel.inner(regions[1]);
        frame.render_widget(panel, regions[1]);
        let sections = Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).split(body);
        let content = lines
            .get(..lines.len().saturating_sub(2))
            .unwrap_or_default();
        let paragraph = Paragraph::new(content.to_vec()).wrap(Wrap { trim: false });
        limit.set(scrollbar::paragraph(frame, sections[0], paragraph, scroll));
        if let Some(message) = lines.last() {
            frame.render_widget(
                Paragraph::new(message.clone()).wrap(Wrap { trim: false }),
                sections[1],
            );
        }
        regions[0]
    } else {
        parts[2]
    };
    let (items, selected): (Vec<ListItem>, Option<usize>) = if let Some(w) = worktrees {
        let items = w
            .entries
            .iter()
            .map(|row| {
                let name = row
                    .path
                    .file_name()
                    .unwrap_or(row.path.as_os_str())
                    .to_string_lossy();
                let label = format!(
                    "{}{} · {}",
                    name,
                    if row.main { " (main)" } else { "" },
                    row.branch.as_deref().unwrap_or("Detached HEAD")
                );
                let width = usize::from(tree_area.width.saturating_sub(5));
                let mut lines: Vec<_> = crate::info_content::wrap(&label, width)
                    .into_iter()
                    .map(Line::from)
                    .collect();
                lines.extend(
                    crate::info_content::wrap(&row.path.display().to_string(), width)
                        .into_iter()
                        .map(Line::from),
                );
                if let Some(error) = &row.unavailable {
                    lines.extend(
                        crate::info_content::wrap(error, width)
                            .into_iter()
                            .map(Line::from),
                    );
                }
                ListItem::new(lines).style(if row.unavailable.is_some() {
                    Style::default().fg(Color::DarkGray)
                } else {
                    Style::default()
                })
            })
            .collect();
        (
            items,
            w.entries
                .iter()
                .position(|r| Some(&r.path) == w.selected.as_ref()),
        )
    } else {
        let items = picker
            .rows
            .iter()
            .map(|row| {
                let mut label = picker
                    .session_label(&row.path)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        crate::path_picker::tree_label(&row.path, row.depth, row.expanded)
                    });
                if let Some(error) = &row.error {
                    label.push_str(&format!(" [{error}]"));
                }
                ListItem::new(safe_text(&label))
            })
            .collect();
        (
            items,
            picker
                .rows
                .iter()
                .position(|r| Some(&r.path) == picker.selected.as_ref()),
        )
    };
    let session_title;
    let title = if let Some(filter) = picker.session_filter() {
        session_title = format!("Projects · Filter: {}", safe_text(filter));
        &session_title
    } else if picker.branches_only {
        "Worktrees"
    } else if picker.worktrees.is_some() {
        if worktrees.is_some() {
            "Folders   [Worktrees]"
        } else {
            "[Folders]   Worktrees"
        }
    } else {
        "Folders"
    };
    if picker.worktrees.is_some() && !picker.branches_only && !text.busy {
        for (label, active) in [("Folders", false), ("Worktrees", true)] {
            let x = tree_area.x + 1 + title.find(label).unwrap() as u16;
            let rect = Rect::new(x, tree_area.y, label.len() as u16, 1).intersection(tree_area);
            crate::modal::control(rect, crate::modal::Control::PathView(active));
        }
    }
    let page = worktrees.map_or(&picker.page, |w| &w.page);
    page.borrow_mut()
        .set_items(usize::from(tree_area.height.saturating_sub(2)), &items);
    let state = worktrees.map_or(&picker.list_state, |w| &w.list_state);
    let mut state = state.borrow_mut();
    state.select(selected);
    let lines = scrollbar::ListLines::new(&items);
    let body = block("", false).inner(tree_area);
    let content = Rect {
        width: body.width.saturating_sub(1),
        ..body
    };
    let manual = hits.offsets.get(mouse::Surface::Paths).is_some();
    if manual {
        frame.render_widget(block(title, picker.focus == 1), tree_area);
    }
    if !hits.manual_list(
        frame,
        mouse::ListViewport::new(
            content,
            scrollbar::inside_border_track(tree_area, body),
            mouse::Surface::Paths,
        ),
        &items,
        selected,
        selection_style(picker.focus == 1, terminal_background),
        |i| {
            (!text.busy).then(|| {
                mouse::Target::Path(
                    worktrees.map_or_else(
                        || picker.rows[i].path.clone(),
                        |w| w.entries[i].path.clone(),
                    ),
                    worktrees.is_some(),
                )
            })
        },
    ) {
        frame.render_stateful_widget(
            List::new(items)
                .block(block(title, picker.focus == 1).padding(ratatui::widgets::Padding::right(1)))
                .highlight_symbol("> ")
                .highlight_style(selection_style(picker.focus == 1, terminal_background)),
            tree_area,
            &mut state,
        );
        let body = block("", false).inner(tree_area);
        if !text.busy {
            let count = worktrees.map_or(picker.rows.len(), |w| w.entries.len());
            let content = Rect {
                width: body.width.saturating_sub(1),
                ..body
            };
            let top = lines.top(state.offset());
            for i in state.offset()..count {
                let y = lines.top(i) - top;
                let end = lines.top(i + 1) - top;
                if end > usize::from(body.height) {
                    break;
                }
                let path = match worktrees {
                    Some(w) => &w.entries[i].path,
                    None => &picker.rows[i].path,
                };
                hits.row(
                    content,
                    y,
                    end - y,
                    mouse::Target::Path(path.clone(), worktrees.is_some()),
                );
            }
        }
        hits.bar(
            frame,
            mouse::ListViewport::new(
                content,
                scrollbar::inside_border_track(tree_area, body),
                mouse::Surface::Paths,
            ),
            lines.total(),
            usize::from(body.height),
            lines.top(state.offset()),
        );
    }
    let ready = !text.busy
        && if session_picker {
            target.is_some()
        } else {
            picker.valid && !picker.loading
        };
    modal_actions(
        frame,
        parts[4],
        "Cancel",
        if session_picker {
            "Review move"
        } else {
            "Use this folder"
        },
        match picker.focus {
            3 => 1,
            2 => 2,
            _ => 0,
        },
        ready,
        true,
    );
    let hint = if session_picker {
        "Type to filter · ←/→ collapse/expand · Enter reviews · Tab controls"
    } else if picker.branches_only {
        "↑/↓ select · Enter reviews · Tab controls"
    } else if picker.focus == 1 && worktrees.is_some() {
        "←/→ views · ↑/↓ select · Enter fills path"
    } else if picker.focus == 1 && picker.worktrees.is_some() {
        "←/→ views · ↑/↓ select · Enter expand"
    } else if picker.focus == 1 {
        "↑/↓ select · Enter expand/collapse"
    } else {
        "Enter focuses Use this folder · Tab controls"
    };
    frame.render_widget(status, parts[3]);
    frame.render_widget(Paragraph::new(hint), parts[5]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    PreviousSessionFolder,
    NextSessionFolder,
    Bindings,
    ToggleDrawer,
    MoveToSession(u64),
    SwapSession(u64, crate::terminal_host::SwapSource),
    SpectateSession(u64),
    OpenSessions,
    OpenSessionRecovery,
    ActivityKey(KeyEvent),
    OpenFolderSession,
    CreateWorktree,
    CreateProject,
    NewProjectSession,
    OpenProjectTranscripts,
    DiscardWorktree,
    ArchiveSession,
    DeleteSession,
    ReleaseSession,
    ReleaseFolderSessions,
    RecoverDiscard,
    GitToggle,
    FolderToggle,
    GitReturn,
    GitUp,
    GitDown,
    GitPreviousMerge,
    GitNextMerge,
    GitPageUp,
    GitPageDown,
    GitLeft,
    GitRight,
    GitHome,
    GitEnd,
    GitFollow,
    GitSelectWorktree,
    CopyGitBranch,
    ToggleSubagents,
    Help,
    PreviousPane,
    EnterFolder,
    CyclePane,
    CyclePaneBack,
    PaneUp,
    PaneDown,
    PaneLeft,
    PaneRight,
    PreviousItem,
    NextItem,
    PageUp,
    PageDown,
    FirstItem,
    LastItem,
    FolderFocus,
    FolderLeft,
    FolderRight,
    ExpandFolderOrFocusSessions,
    Resume,
    BackgroundTerminal,
    Info,
    WorktreeInfo,
    CommitInfo,
    CommitDetailsKey(KeyCode),
    Relink,
    ForkSession,
    MoveFolder,
    Recover,
    Create,
    Archives,
    Search,
    Refresh,
    Quit,
}

impl Command {
    fn targets_session_row(self) -> bool {
        matches!(
            self,
            Self::Resume
                | Self::Info
                | Self::Relink
                | Self::ArchiveSession
                | Self::DeleteSession
                | Self::ReleaseSession
        )
    }
}

fn available_when_folders_hidden(command: Command) -> bool {
    matches!(
        command,
        Command::Bindings
            | Command::FolderToggle
            | Command::OpenSessions
            | Command::OpenSessionRecovery
            | Command::ActivityKey(_)
            | Command::MoveToSession(_)
            | Command::SwapSession(..)
            | Command::SpectateSession(_)
            | Command::BackgroundTerminal
            | Command::Help
            | Command::Quit
            | Command::Refresh
            | Command::CyclePane
            | Command::CyclePaneBack
            | Command::PaneUp
            | Command::PaneDown
            | Command::PaneLeft
            | Command::PaneRight
            | Command::EnterFolder
            | Command::OpenFolderSession
            | Command::PreviousPane
    )
}

#[derive(Clone)]
pub struct MenuEntry {
    command: Command,
    section: &'static str,
    group: &'static str,
    destination: Option<crate::terminal_host::Destination>,
    shortcut: String,
    pub label: &'static str,
}
fn open_help(browser: &Browser, view: &mut View) {
    view.project_filter = Default::default();
    view.help = false;
    if let Some(picker) = &mut view.open_sessions
        && !picker.history.focused
    {
        let rows = activity::rows(browser, &view.stop_rows);
        picker.selected = rows
            .get(picker.selection(&rows))
            .map(|row| row.session.key.clone());
    }
    let entries = menu_entries(browser, view);
    view.help_selected = entries
        .iter()
        .position(|entry| unavailable(entry.command, browser, view).is_none())
        .unwrap_or(0);
    view.help_entries = Some(entries);
    view.help = true;
    view.help_control = 0;
    view.help_query.clear();
    view.help_page.get_mut().clear();
}
fn menu_entries(browser: &Browser, view: &View) -> Vec<MenuEntry> {
    // Keep action identities stable while a menu is open. Availability is still
    // checked on every render and activation, so a refresh cannot redirect Enter.
    if view.help {
        if let Some(entries) = &view.help_entries {
            return entries.clone();
        }
    }
    use Command::*;
    let navigation_entries = session_navigation::menu_entries(browser, view);
    if view.open_sessions.is_some() {
        let mut entries: Vec<_> = [
            (
                KeyCode::Enter.into(),
                "Open session",
                "open.select",
                "Enter",
            ),
            (
                KeyCode::Char('i').into(),
                "Session information",
                "session.info",
                "i",
            ),
            (
                KeyCode::Delete.into(),
                "Stop session",
                "session.stop",
                STOP_SESSION_SHORTCUT,
            ),
            (KeyCode::Up.into(), "Previous session", "list.up", "Up"),
            (KeyCode::Down.into(), "Next session", "list.down", "Down"),
            (
                KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL),
                "Previous folder",
                "open.previous-folder",
                "Ctrl+Up",
            ),
            (
                KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL),
                "Next folder",
                "open.next-folder",
                "Ctrl+Down",
            ),
            (
                KeyCode::PageUp.into(),
                "Previous page",
                "list.page-up",
                "PageUp",
            ),
            (
                KeyCode::PageDown.into(),
                "Next page",
                "list.page-down",
                "PageDown",
            ),
            (KeyCode::Home.into(), "First session", "list.first", "Home"),
            (KeyCode::End.into(), "Last session", "list.last", "End"),
            (
                KeyCode::Esc.into(),
                "Close Activity panel",
                "open.close",
                "Esc",
            ),
        ]
        .into_iter()
        .map(|(key, label, id, fallback)| MenuEntry {
            command: ActivityKey(key),
            section: "Activity panel",
            group: "Activity panel",
            destination: None,
            label,
            shortcut: if key.code == KeyCode::Esc {
                view.bindings.open_sessions_close_hint()
            } else {
                view.bindings.hint(id, fallback)
            },
        })
        .collect();
        if !view.terminals.borrow().session_history().is_empty() {
            entries.push(MenuEntry {
                command: ActivityKey(KeyCode::Tab.into()),
                section: "Activity panel",
                group: "Activity panel",
                destination: None,
                label: "Switch between projects and session history",
                shortcut: view.bindings.hint("open.section", "Tab / Shift+Tab"),
            });
        }
        entries.extend(navigation_entries);
        return entries;
    }
    let stop_session = |section| {
        (
            ReleaseSession,
            section,
            STOP_SESSION_SHORTCUT,
            "Stop session",
        )
    };
    let folder_child = if view.context() == 0 {
        view.folder_child(browser)
    } else {
        None
    };
    let (folder_enter, folder_enter_label) = match folder_child {
        Some(FolderChild::Conversation(_)) => (OpenFolderSession, "Open session"),
        Some(FolderChild::OpenTerminals(_)) => (OpenFolderSession, "Open terminals…"),
        None => (EnterFolder, "Open workspace"),
    };
    let mut entries = vec![
        (Help, "General", "?", "Help / actions"),
        (Quit, "General", "q / Ctrl-C", "Quit tracr"),
        (Search, "General", "/", "Search sessions"),
        (Refresh, "General", "r", "Refresh sessions"),
        (
            Archives,
            "General",
            "a",
            if browser.include_archived {
                "Hide archived sessions"
            } else {
                "Show archived sessions"
            },
        ),
        (Recover, "General", "u", "Inspect/recover relocation"),
        (CyclePane, "Navigation", "Tab", "Next control"),
        (CyclePaneBack, "Navigation", "Shift-Tab", "Previous control"),
        (
            PreviousPane,
            "Navigation",
            "← / Esc / Backspace",
            "Projects",
        ),
        (folder_enter, "Projects", "Enter", folder_enter_label),
        (
            PreviousItem,
            "Navigation",
            "↑ / k",
            "Previous item / scroll up",
        ),
        (NextItem, "Navigation", "↓ / j", "Next item / scroll down"),
        (PageUp, "Navigation", "PageUp", "Previous page"),
        (PageDown, "Navigation", "PageDown", "Next page"),
        (FirstItem, "Navigation", "Home", "First item"),
        (LastItem, "Navigation", "End", "Last item"),
    ];
    entries.retain(|entry| {
        (entry.0 != Recover || view.recovery_available)
            && (!matches!(entry.0, EnterFolder | OpenFolderSession) || view.context() == 0)
            && (entry.0 != PreviousPane || view.context() == 1)
            && (!matches!(entry.0, PageUp | PageDown | FirstItem | LastItem) || view.context() != 2)
    });
    if view.context() == 0 {
        entries.push((
            FolderToggle,
            "Projects",
            "b",
            if view.folders_hidden {
                "Expand folder tree"
            } else {
                "Collapse folder tree"
            },
        ));
        entries.extend([(
            FolderLeft,
            "Projects",
            "← / h",
            if folder_child.is_some() {
                "Select owning folder"
            } else {
                "Collapse folder / select parent"
            },
        )]);
        if folder_child.is_none() {
            entries.extend([(FolderRight, "Projects", "l", "Expand folder")]);
        } else if matches!(folder_child, Some(FolderChild::Conversation(_))) {
            entries.push((Info, "Projects", "i", "Session information"));
            entries.push(stop_session("Projects"));
        }
    } else {
        let create_on_enter = view.session_create_selected(browser)
            || (browser.visible().is_empty()
                && empty_enter_creates(browser)
                && view.selected_session_terminal(browser).is_none());
        if !create_on_enter {
            entries.push((Resume, "Sessions", "Enter", "Open session"));
        }
        let create_shortcut = if create_on_enter { "Enter / n" } else { "n" };
        entries.push((Create, "Sessions", create_shortcut, "Create new session"));
        if view.context() == 1
            && view
                .workspace
                .active
                .as_ref()
                .and_then(crate::workspace::Workspace::setup_target)
                .is_some_and(|setup| setup.initialized() == Ok(false))
        {
            entries.push((CreateProject, "Sessions", "", "Create project"));
        }
        entries.extend([
            (Info, "Sessions", "i", "Session information"),
            (Relink, "Sessions", "m", "Move session"),
            (ForkSession, "Sessions", "F", "Fork into worktree"),
            (ArchiveSession, "Sessions", "Shift+A", "Archive session"),
            (DeleteSession, "Sessions", "Shift+Del", "Delete session…"),
            stop_session("Sessions"),
        ]);
    }
    if view.context() == 1 {
        if selected_checkout(browser).is_some() {
            entries.push((WorktreeInfo, "Sessions", "", "Worktree information"));
        }
        entries.push((MoveFolder, "Sessions", "", "Move folder"));
        if matches!(browser.folder, FolderFilter::Path(_)) {
            entries.push((ReleaseFolderSessions, "Sessions", "", "Stop sessions…"));
        }
        if view.can_open_git() {
            entries.push((CreateWorktree, "Sessions", "", "Create worktree"));
            if let Some(selected) = crate::worktree_discard_ui::selected(browser)
                && view
                    .discard_recovery_root
                    .as_deref()
                    .is_none_or(|root| root == selected)
                && crate::worktree_discard_ui::unavailable(browser).is_none()
            {
                entries.push((DiscardWorktree, "Sessions", "", "Discard worktree…"));
            }
        }
    }
    if view.discard_recovery_root.is_some() && view.context() != 2 {
        entries.push((RecoverDiscard, "Projects", "D", "Review unfinished discard"));
    }
    if view.context() == 2 {
        entries
            .retain(|entry| matches!(entry.0, Help | Quit | Refresh | CyclePane | CyclePaneBack));
        entries.push((
            GitToggle,
            "Git",
            "b",
            if view.git_hidden {
                "Expand Git history"
            } else {
                "Collapse Git history"
            },
        ));
        if matches!(
            selected_git_context(browser),
            Some(crate::git_discovery::Outcome::Repository { root: Some(_), .. })
        ) {
            entries.push((OpenProjectTranscripts, "Git", "", "Shared transcripts"));
            entries.push((CreateProject, "Git", "", "Create project in this checkout"));
            if !creation_sources(browser).is_empty() {
                entries.push((NewProjectSession, "Git", "", "New project session"));
            }
        }
        if !view.git_hidden && !view.git_size_limited {
            let git_conversation = selected_git_session(browser, view);
            let session_selected = !view.git_details_focused && git_conversation.is_some();
            let changes_selected = selected_working_changes(browser, view).is_some();
            entries.push((
                if session_selected { Info } else { CommitInfo },
                "Git",
                "i",
                if session_selected {
                    "Session information"
                } else if view.git_details_focused {
                    "Focus Git history"
                } else if view.git_details_visible {
                    if changes_selected {
                        "Focus working changes"
                    } else {
                        "Focus commit details"
                    }
                } else if changes_selected {
                    "Working changes information"
                } else {
                    "Commit information"
                },
            ));
            if changes_selected {
                if !view.git_details_focused {
                    entries.push((CommitInfo, "Git", "Enter", "Open working changes"));
                }
            } else if !view.git_details_focused
                && view.git_sessions.borrow().branch_name().is_some()
            {
                entries.push((CopyGitBranch, "Git", "Enter", "Copy branch name"));
            } else {
                entries.push((
                    GitSelectWorktree,
                    "Git",
                    "Enter",
                    if git_conversation.is_some() {
                        "Open session"
                    } else if view
                        .history
                        .rows
                        .get(view.history.selected)
                        .is_some_and(|row| row.stash.is_some())
                    {
                        "Describe saved stash"
                    } else {
                        "Select worktree folder"
                    },
                ));
            }
            entries.push((
                CreateWorktree,
                "Git",
                "w",
                "Create worktree from selected commit",
            ));
            if session_selected {
                entries.push(stop_session("Git"));
                entries.push((ForkSession, "Git", "F", "Fork into worktree"));
                if git_conversation.is_some_and(|row| row.branch.is_none()) {
                    entries.push((Relink, "Git", "m", "Move session"));
                }
            }
            entries.extend([
                (GitUp, "Git", "↑ / k", "Previous commit/session"),
                (GitDown, "Git", "↓ / j", "Next commit/session"),
                (
                    GitPreviousMerge,
                    "Git",
                    "Ctrl+Up",
                    "Previous merge or unmerged branch",
                ),
                (GitNextMerge, "Git", "Ctrl+Down", "Next merge commit"),
                (GitLeft, "Git", "← / h", "Scroll left"),
                (GitRight, "Git", "l", "Scroll right"),
                (GitPageUp, "Git", "PageUp", "Previous page"),
                (GitPageDown, "Git", "PageDown", "Next page"),
                (GitHome, "Git", "Home", "First loaded item"),
                (GitEnd, "Git", "End", "Last loaded item"),
            ]);
        }
        entries.push((GitReturn, "Navigation", "Esc", "Hide modes"));
    }
    if view.git_details_focused {
        entries.retain(|entry| {
            !matches!(
                entry.0,
                GitUp
                    | GitDown
                    | GitPreviousMerge
                    | GitNextMerge
                    | GitLeft
                    | GitRight
                    | GitPageUp
                    | GitPageDown
                    | GitHome
                    | GitEnd
            )
        });
        let actions: &[(KeyCode, &str, &str)] = if let Some(pane) = &view.working_changes {
            if pane.showing_diff() {
                &[
                    (KeyCode::Backspace, "Backspace", "Return to changed files"),
                    (KeyCode::Up, "↑ / k", "Scroll diff up"),
                    (KeyCode::Down, "↓ / j", "Scroll diff down"),
                ]
            } else {
                &[
                    (
                        KeyCode::Enter,
                        "Enter",
                        "Toggle heading or open changed file",
                    ),
                    (KeyCode::Left, "←", "Collapse heading"),
                    (KeyCode::Right, "→", "Expand heading"),
                    (KeyCode::Up, "↑ / k", "Previous row"),
                    (KeyCode::Down, "↓ / j", "Next row"),
                ]
            }
        } else {
            &[
                (KeyCode::Left, "←", "Previous details tab"),
                (KeyCode::Right, "→", "Next details tab"),
                (KeyCode::Up, "↑ / k", "Scroll details up"),
                (KeyCode::Down, "↓ / j", "Scroll details down"),
                (KeyCode::PageUp, "PageUp", "Scroll details page up"),
                (KeyCode::PageDown, "PageDown", "Scroll details page down"),
                (KeyCode::Home, "Home", "Start of details"),
                (KeyCode::End, "End", "End of details"),
                (KeyCode::Char('c'), "c", "Copy commit details"),
                (KeyCode::Char('y'), "y", "Copy commit hash"),
            ]
        };
        let section = if view.working_changes.is_some() {
            "Working changes"
        } else {
            "Commit details"
        };
        for &(code, shortcut, label) in actions {
            entries.push((CommitDetailsKey(code), section, shortcut, label));
        }
    }
    entries.push((ToggleDrawer, "Navigation", "", "Toggle Workspace menu"));
    entries.retain(|entry| !matches!(entry.0, PreviousPane | FolderToggle | GitToggle));
    if view.drawer_open && view.terminals.borrow().active.is_some() {
        entries.insert(
            0,
            (BackgroundTerminal, "Terminals", "Ctrl+B", "Open Sessions"),
        );
    }
    if view.drawer_open && view.context() == 0 {
        entries.extend([
            (
                PreviousSessionFolder,
                "Projects",
                "Ctrl+Up",
                "Previous folder with open sessions",
            ),
            (
                NextSessionFolder,
                "Projects",
                "Ctrl+Down",
                "Next folder with open sessions",
            ),
        ]);
        entries.push((
            ExpandFolderOrFocusSessions,
            "Projects",
            "→",
            "Expand folder",
        ));
    } else if view.drawer_open && view.context() == 2 && !view.git_details_visible {
        entries.push((BackgroundTerminal, "Navigation", "→", "Open Sessions"));
    }
    if !view.drawer_open && view.terminals.borrow().active.is_some() {
        entries.retain(|entry| !matches!(entry.0, CyclePane | CyclePaneBack));
    } else if !view.drawer_open {
        for entry in &mut entries {
            if entry.0 == CyclePane {
                entry.2 = "Tab / ←";
                entry.3 = "Open Workspace menu";
            }
        }
    } else if view.drawer_open && view.history.present() {
        entries.push((PaneUp, "Navigation", "Alt+Up / Alt+Left", "Previous tab"));
        entries.push((PaneDown, "Navigation", "Alt+Down / Alt+Right", "Next tab"));
    }
    if view.git_details_visible {
        entries.retain(|entry| !(entry.0 == ToggleDrawer && entry.2 == "→"));
        for entry in &mut entries {
            match entry.0 {
                CyclePane | CyclePaneBack => {
                    entry.3 = if view.working_changes.is_some() {
                        "Switch Git / working changes"
                    } else {
                        "Switch Git / commit details"
                    }
                }
                PaneUp => entry.3 = "Focus Git Worktrees",
                PaneDown => {
                    entry.3 = if view.working_changes.is_some() {
                        "Focus working changes"
                    } else {
                        "Focus commit details"
                    }
                }
                _ => {}
            }
        }
    }
    entries
        .retain(|entry| entry.0 != CreateWorktree || worktree_unavailable(browser, view).is_none());
    let has_codex = browser
        .specs
        .iter()
        .any(|spec| matches!(spec, crate::browser::SourceSpec::Codex { .. }));
    if has_codex || !browser.open_sessions().is_empty() {
        entries.push((OpenSessions, "Sessions", "", "Activity panel"));
    }
    if view.context() == 0 {
        let index = entries
            .iter()
            .position(|e| e.0 == CreateWorktree)
            .unwrap_or(entries.len());
        entries.insert(
            index,
            (
                FolderFocus,
                "Projects",
                "z",
                if browser.focus_root.is_some() {
                    "Zoom out of folder"
                } else {
                    "Zoom into selected folder"
                },
            ),
        );
    }
    if let Some((_, group)) = selected_subagent_group(browser, view) {
        let section = match view.context() {
            0 => "Projects",
            1 => "Sessions",
            _ => "Git",
        };
        entries.push((
            ToggleSubagents,
            section,
            "",
            if group.expanded {
                "Collapse child sessions"
            } else {
                "Expand child sessions"
            },
        ));
    }
    if view.context() == 0 && view.folders_hidden {
        entries.retain(|entry| available_when_folders_hidden(entry.0));
    }
    entries.push((Bindings, "General", "", "Keyboard shortcuts"));
    entries.push((
        OpenSessionRecovery,
        "General",
        "",
        "Recover unlinked or unknown sessions",
    ));
    let tab_section = match view.context() {
        0 => "Projects",
        1 => "Sessions",
        _ => "Git",
    };
    if view.workspace_search_visible() {
        for (command, _, shortcut, _) in &mut entries {
            *shortcut = match command {
                Quit => "Ctrl-C",
                PreviousItem => "↑",
                NextItem => "↓",
                Search | Refresh | Archives | Create | Recover | Info | Relink | ForkSession
                | ArchiveSession => "",
                ReleaseSession => "Delete",
                _ => *shortcut,
            };
        }
    }
    let mut entries: Vec<_> = entries
        .into_iter()
        .map(|(command, section, shortcut, label)| MenuEntry {
            command,
            section,
            destination: None,
            group: if section == tab_section
                || matches!(
                    command,
                    PreviousItem | NextItem | PageUp | PageDown | FirstItem | LastItem
                ) {
                tab_section
            } else {
                "Global"
            },
            shortcut: if command == OpenSessions {
                view.bindings.open_sessions_menu_hint(browser, view)
            } else if command == ToggleDrawer {
                view.bindings.hint("drawer.toggle", "")
            } else {
                view.bindings.menu_hint(browser, view, shortcut)
            },
            label,
        })
        .collect();
    // Capture a stable order on opening; live availability must not move selection.
    entries.sort_by_key(|entry| {
        if entry.group == tab_section {
            (
                0,
                unavailable(entry.command, browser, view).is_some(),
                usize::from(entry.section == "Navigation"),
            )
        } else {
            let rank = match entry.section {
                "Navigation" => 1,
                "Terminals" => 2,
                _ => 3,
            };
            (1, false, rank)
        }
    });
    entries.extend(navigation_entries);
    if view.context() == 0 && !view.workspace_actions_focused() {
        for entry in &mut entries {
            entry.shortcut = bindings::folder_shortcuts(&entry.shortcut);
        }
    }
    entries
}

fn sync_git_details(browser: &Browser, view: &mut View) {
    if let Some(info) = &view.git_details {
        view.git_details_tab = info.selected_tab();
    }
    // A pending checkout navigation cannot reuse the previous checkout’s changes.
    let changes = view
        .git_details_visible
        .then(|| selected_working_changes(browser, view))
        .flatten();
    if view
        .working_changes
        .as_ref()
        .map(working_changes::Pane::root)
        != changes.as_deref()
    {
        view.working_changes = changes.map(|root| working_changes::Pane::new(root, browser));
    }
    if view.working_changes.is_some() {
        view.git_details = None;
        view.git_details_key = None;
        return;
    }
    // The commit pane can retain details while the matching graph preview is visible.
    if view.git_details_visible && git_preview_pending(browser, view) {
        return;
    }
    let selected = view
        .git_details_visible
        .then(|| selected_commit(browser, view))
        .flatten();
    if selected != view.git_details_key {
        match (selected.as_ref(), view.git_details.as_mut()) {
            (Some((repository, oid)), Some(info)) => info.retarget(repository.clone(), oid.clone()),
            (Some((repository, oid)), None) => {
                view.git_details = Some(
                    crate::commit_info::Dialog::new(repository.clone(), oid.clone())
                        .with_tab(view.git_details_tab),
                );
            }
            (None, _) => view.git_details = None,
        }
        view.git_details_key = selected;
    }
    if view.git_details_key.is_none() {
        view.git_details = None;
    }
}

pub(crate) fn selected_working_changes(
    browser: &Browser,
    view: &View,
) -> Option<std::path::PathBuf> {
    if git_preview_blocked(browser, view)
        || !view.git_focus
        || view.git_hidden
        || view.git_size_limited
    {
        return None;
    }
    let mut presentation = view.git_sessions.borrow_mut();
    presentation.sync_with_retained(browser, &view.history, view.stop_rows.sessions());
    presentation
        .working_changes()
        .map(std::path::Path::to_path_buf)
}

fn selected_commit(browser: &Browser, view: &View) -> Option<(std::path::PathBuf, String)> {
    if git_preview_blocked(browser, view)
        || !view.git_focus
        || view.git_hidden
        || view.git_size_limited
        || selected_working_changes(browser, view).is_some()
        || (!view.git_details_visible && selected_git_session(browser, view).is_some())
    {
        return None;
    }
    let mut presentation = view.git_sessions.borrow_mut();
    presentation.sync_with_retained(browser, &view.history, view.stop_rows.sessions());
    let anchor = presentation.anchor()?;
    Some((
        view.history.repository()?,
        view.history.rows.get(anchor)?.oid.clone()?,
    ))
}

fn worktree_unavailable(browser: &Browser, view: &View) -> Option<String> {
    if view.git_focus && git_preview_blocked(browser, view) {
        return Some("Wait for the selected Git history to load.".into());
    }
    if view.git_focus
        && view
            .history
            .rows
            .get(view.history.selected)
            .is_some_and(|row| row.stash.is_some())
    {
        return Some("Select a commit rather than a stash to create a worktree.".into());
    }
    if view.git_focus
        && (selected_git_session(browser, view).is_some()
            || selected_working_changes(browser, view).is_some())
    {
        return Some("Select a commit to create a worktree.".into());
    }
    if creation_sources(browser).is_empty() {
        return Some("Fixture data is browse-only.".into());
    }
    let FolderFilter::Path(path) = &browser.folder else {
        return Some("Select a Git checkout first.".into());
    };
    let Some(owner) = browser.ownership.get(path) else {
        return Some("Wait for Git discovery to finish.".into());
    };
    if owner.generation != browser.git_generation {
        return Some("Wait for Git discovery to finish.".into());
    }
    match &owner.outcome {
        Some(crate::git_discovery::Outcome::Repository { repository, .. }) => {
            if view.git_focus && view.history.repository().as_ref() != Some(&repository.common_dir)
            {
                return Some("Wait for history of the selected repository to load.".into());
            }
        }
        Some(crate::git_discovery::Outcome::NotRepository) => {
            return Some("The selected folder is not a Git checkout.".into());
        }
        _ => return Some("Git repository information is unavailable or still loading.".into()),
    }
    if view.git_focus
        && (view.git_hidden
            || view.git_size_limited
            || view
                .history
                .rows
                .get(view.history.selected)
                .and_then(|row| row.oid.as_ref())
                .is_none())
    {
        return Some("Select a visible Git commit first.".into());
    }
    None
}

fn unavailable(command: Command, browser: &Browser, view: &View) -> Option<String> {
    if view.chooser_open()
        && matches!(
            command,
            Command::MoveFolder
                | Command::CreateWorktree
                | Command::CreateProject
                | Command::DiscardWorktree
                | Command::ReleaseFolderSessions
        )
    {
        return Some("Open a workspace first.".into());
    }
    if let Command::ActivityKey(key) = command {
        if matches!(key.code, KeyCode::Esc | KeyCode::Tab) {
            return None;
        }
        let selected = view
            .open_sessions
            .as_ref()
            .and_then(OpenSessionPicker::focused_key);
        return match activity::rows(browser, &view.stop_rows)
            .iter()
            .find(|row| Some(&row.session.key) == selected)
        {
            None => Some("Select a session first.".into()),
            _ => None,
        };
    }
    if command.targets_session_row() && view.context() == 1 && view.session_create_selected(browser)
    {
        return Some("Select a session first.".into());
    }
    match command {
        Command::FolderFocus
            if browser.focus_root.is_none() && !matches!(browser.folder, FolderFilter::Path(_)) =>
        {
            Some("Select a concrete folder first.".into())
        }
        Command::CreateWorktree => worktree_unavailable(browser, view),
        Command::CommitInfo
            if selected_commit(browser, view).is_none()
                && selected_working_changes(browser, view).is_none() =>
        {
            Some("Select a visible Git commit first.".into())
        }
        Command::GitSelectWorktree if selected_working_changes(browser, view).is_some() => {
            Some("Select a commit to open its worktree.".into())
        }
        Command::CopyGitBranch if selected_git_branch(browser, view).is_none() => {
            Some("Select a visible Git branch first.".into())
        }
        Command::FolderLeft | Command::FolderRight
            if !matches!(browser.folder, FolderFilter::Path(_)) =>
        {
            Some("Select a concrete folder first.".into())
        }
        Command::WorktreeInfo if selected_checkout(browser).is_none() => {
            Some("Select a checkout folder first.".into())
        }
        Command::Info => selected_or_retained_session(browser, view).err(),
        Command::Relink => relink_session(browser, view).err(),
        Command::ToggleSubagents if selected_subagent_group(browser, view).is_none() => {
            Some("Select a parent conversation.".into())
        }
        Command::ForkSession => fork_session(browser, view).err(),
        Command::ArchiveSession => session_archive_target(browser, view).err(),
        Command::DeleteSession
            if view.context() != 1 || view.selected_session_terminal(browser).is_some() =>
        {
            Some("Select a saved session in Search.".into())
        }
        Command::DeleteSession => session_delete_target(browser, view).err(),
        Command::OpenFolderSession if view.folder_child(browser).is_none() => {
            Some("Select an open session first.".into())
        }
        Command::ReleaseSession | Command::ReleaseFolderSessions
            if view.context() == 0
                && (view.folder_child(browser).is_none()
                    != (command == Command::ReleaseFolderSessions)) =>
        {
            Some("Select the intended session or folder first.".into())
        }
        Command::ReleaseFolderSessions => folder_release_targets(browser, view).err(),
        Command::ReleaseSession => release_targets(browser, view).err(),
        Command::MoveFolder | Command::DiscardWorktree
            if view.context() == 0 && view.folder_child(browser).is_some() =>
        {
            Some("Select the owning folder first.".into())
        }
        Command::MoveFolder => crate::folder_move_ui::unavailable(browser),
        Command::Create => {
            if view.chooser_open() {
                return Some("Open a workspace to create a session.".into());
            }
            if browser.loading() && !(view.drawer_open && view.workspace_sessions) {
                Some("Wait for discovery to finish.".into())
            } else if creation_sources(browser).is_empty() {
                Some("Fixture data is browse-only.".into())
            } else if view.drawer_open && view.context() == 1 {
                workspace_folder(browser, view)
                    .is_none()
                    .then(|| "Select a concrete folder first.".into())
            } else if !matches!(browser.folder, FolderFilter::Path(_)) {
                Some("Select a concrete folder first.".into())
            } else {
                None
            }
        }
        Command::Resume
            if view.context() == 1 && view.selected_session_terminal(browser).is_some() =>
        {
            None
        }
        Command::Resume
            if browser
                .selected
                .as_ref()
                .is_some_and(|key| view.terminals.borrow().hosted_session_id(key).is_some()) =>
        {
            None
        }
        Command::Resume => {
            let session = selected_saved_row(browser, view);
            let Some(session) = session else {
                return Some("Select a session first.".into());
            };
            if creation_sources(browser).is_empty() {
                return Some("Fixture data is browse-only.".into());
            }
            if let Some(reason) = crate::domain::resume_blocker(&session) {
                return Some(reason.into());
            }
            match browser.details.get(&session.key) {
                Some(Ok(Some(detail))) => crate::domain::resume_blocker(detail).map(str::to_owned),
                Some(Ok(None)) => Some("Session no longer available; refresh the list.".into()),
                Some(Err(error)) => Some(error.clone()),
                None => None,
            }
        }
        _ => None,
    }
}
fn filtered_menu_entries(browser: &Browser, view: &View) -> Vec<MenuEntry> {
    let query = view.help_query.to_lowercase();
    menu_entries(browser, view)
        .into_iter()
        .filter(|entry| {
            let text = format!(
                "{} {} {} {}",
                entry.group, entry.section, entry.label, entry.shortcut
            )
            .to_lowercase();
            query.split_whitespace().all(|term| text.contains(term))
        })
        .collect()
}

fn draw_help(frame: &mut Frame<'_>, browser: &Browser, view: &View, hits: &mut mouse::HitMap) {
    let inner = crate::modal::shell(frame, "Actions & shortcuts", 80, 28);
    if inner.width < 26 || inner.height < 7 {
        view.help_page.borrow_mut().clear();
        frame.render_widget(
            Paragraph::new(if view.help_query.is_empty() {
                "Enlarge terminal. Esc closes."
            } else {
                "Enlarge terminal. Esc clears the filter."
            })
            .wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }
    let search_area = Rect::new(inner.x, inner.y, inner.width, 1);
    crate::modal::control(search_area, crate::modal::Control::Field(0, 0));
    let query = format!("Search: {}", view.help_query);
    // Keep the end of a long query visible while editing.
    let overflow =
        unicode_width::UnicodeWidthStr::width(query.as_str()).saturating_sub(inner.width as usize);
    frame.render_widget(
        Paragraph::new(query)
            .scroll((0, overflow.min(u16::MAX as usize) as u16))
            .style(Style::default().fg(if view.help_control == 0 {
                Color::Cyan
            } else {
                Color::DarkGray
            })),
        search_area,
    );
    let mut header_height = 1;
    if view.context() == 2 {
        use crate::git::BranchStatus;
        let key = Line::from(vec![
            branch_glyph(Some(view), &BranchStatus::Open),
            Span::raw(" Open  "),
            branch_glyph(Some(view), &BranchStatus::Merged),
            Span::raw(" Merged  "),
            branch_glyph(Some(view), &BranchStatus::Default),
            Span::raw(" Default branch"),
        ]);
        frame.render_widget(key, Rect::new(inner.x, inner.y + 1, inner.width, 1));
        header_height += 1;
    }
    let regions = crate::modal::regions(Rect::new(
        inner.x,
        inner.y + header_height,
        inner.width,
        inner.height - header_height,
    ));
    let sections = [regions.body, regions.status, regions.hints];
    let entries = filtered_menu_entries(browser, view);
    let selected = view.help_selected.min(entries.len().saturating_sub(1));
    modal_actions(
        frame,
        regions.actions,
        "Close",
        "Run action",
        view.help_control,
        entries
            .get(selected)
            .is_some_and(|entry| unavailable(entry.command, browser, view).is_none()),
        true,
    );
    let mut items = Vec::new();
    if entries.is_empty() {
        items.push(ListItem::new("No matching actions"));
    }
    let mut last_section = "";
    let mut selected_row = 0;
    let mut entry_rows = Vec::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        if entry.group != last_section {
            if !last_section.is_empty() {
                items.push(ListItem::new(""));
                items.push(ListItem::new(Line::styled(
                    "─".repeat(usize::from(sections[0].width.saturating_sub(3))),
                    Style::default().fg(Color::DarkGray),
                )));
            }
            items.push(ListItem::new(Line::styled(
                entry.group,
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )));
            last_section = entry.group;
        }
        entry_rows.push(items.len());
        if i == selected {
            selected_row = items.len();
        }
        let disabled = unavailable(entry.command, browser, view).is_some();
        let style = if disabled {
            Style::default().fg(Color::DarkGray)
        } else {
            Style::default()
        };
        let lines = if sections[0].width >= 68 {
            vec![Line::from(vec![
                Span::styled(
                    format!("{:<22}", entry.shortcut),
                    style.add_modifier(Modifier::BOLD),
                ),
                Span::styled(entry.label, style),
            ])]
        } else {
            let mut lines = vec![Line::styled(
                entry.shortcut.clone(),
                style.add_modifier(Modifier::BOLD),
            )];
            let mut line = String::new();
            for word in entry.label.split_whitespace() {
                if !line.is_empty()
                    && line.len() + 1 + word.len()
                        > usize::from(sections[0].width.saturating_sub(3))
                {
                    lines.push(Line::styled(std::mem::take(&mut line), style));
                }
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
            lines.push(Line::styled(line, style));
            lines
        };
        items.push(ListItem::new(lines));
    }
    let lines = scrollbar::ListLines::new(&items);
    let body = scrollbar::content_area(sections[0], lines.total());
    view.help_page.borrow_mut().set(
        usize::from(body.height),
        entry_rows.iter().map(|&row| lines.top(row)).collect(),
    );
    let mut state =
        ListState::default().with_selected((!entries.is_empty()).then_some(selected_row));

    if !hits.manual_list(
        frame,
        mouse::ListViewport::new(
            body,
            scrollbar::border_track(sections[0], body),
            mouse::Surface::Menu,
        ),
        &items,
        state.selected(),
        selection_style(view.help_control == 0, view.terminal_background),
        |i| {
            entry_rows
                .binary_search(&i)
                .ok()
                .map(|j| mouse::Target::Menu(entries[j].command))
        },
    ) {
        frame.render_stateful_widget(
            List::new(items)
                .highlight_symbol("> ")
                .highlight_style(selection_style(
                    view.help_control == 0,
                    view.terminal_background,
                )),
            body,
            &mut state,
        );
        for (entry, i) in entries
            .iter()
            .zip(entry_rows)
            .filter(|(_, i)| *i >= state.offset())
        {
            let y = lines.top(i) - lines.top(state.offset());
            let end = lines.top(i + 1) - lines.top(state.offset());
            if end > usize::from(body.height) {
                break;
            }
            hits.row(body, y, end - y, mouse::Target::Menu(entry.command));
        }
        if body.width < sections[0].width {
            hits.bar(
                frame,
                mouse::ListViewport::new(
                    body,
                    scrollbar::border_track(sections[0], body),
                    mouse::Surface::Menu,
                ),
                lines.total(),
                usize::from(body.height),
                lines.top(state.offset()),
            );
        }
    }
    if let Some(reason) = entries
        .get(selected)
        .and_then(|entry| unavailable(entry.command, browser, view))
    {
        frame.render_widget(
            Paragraph::new(reason).wrap(Wrap { trim: false }),
            sections[1],
        );
    }
    let controls = if inner.width >= 51 {
        "Type to filter · ↑/↓ select · Enter run"
    } else {
        "↑↓ · Enter run"
    };
    let escape = if view.help_query.is_empty() {
        "Esc close"
    } else {
        "Esc clear"
    };
    frame.render_widget(
        Paragraph::new(
            view.bindings
                .footer(browser, view, &format!("{controls} · {escape}")),
        ),
        sections[2],
    );
}

pub(crate) fn aggregate_color(status: crate::domain::DisplayStatus) -> Option<Color> {
    if status.reviewing {
        Some(crate::activity_animation::REVIEWING)
    } else if status.finished {
        Some(crate::activity_animation::LAVENDER)
    } else {
        activity_color(status.runtime)
    }
}
pub(crate) fn activity_color(status: crate::domain::RuntimeStatus) -> Option<Color> {
    use crate::domain::RuntimeStatus::*;
    match status {
        Running | Idle | Error | Waiting { .. } => Some(session_status_color(status)),
        Unloaded | Unknown => None,
    }
}

pub(crate) fn session_status_color(status: crate::domain::RuntimeStatus) -> Color {
    use crate::domain::RuntimeStatus::*;
    match status {
        Running => crate::activity_animation::RUNNING,
        Idle => IDLE_COLOR,
        Waiting { .. } => WAITING_COLOR,
        Unloaded => Color::Cyan,
        Unknown => Color::Magenta,
        Error => Color::Red,
    }
}
fn session_title(
    view: &View,
    session: &crate::domain::SessionSummary,
    status: crate::domain::DisplayStatus,
    width: u16,
    compact_status: bool,
) -> Line<'static> {
    session_label(
        view,
        session_indicator(view, view.terminals.borrow().session_location(&session.key)),
        &safe_text(&session.title),
        session.archived,
        status,
        width,
        compact_status,
    )
}

fn session_label(
    view: &View,
    [marker, gap]: [Span<'static>; 2],
    title: &str,
    archived: bool,
    status: crate::domain::DisplayStatus,
    width: u16,
    compact_status: bool,
) -> Line<'static> {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let title = format!("{}{}", if archived { "[archived] " } else { "" }, title);
    let width = width.saturating_sub(2);
    let Some(label) = status.label() else {
        return Line::from(vec![
            marker,
            gap,
            Span::styled(title, Style::default().add_modifier(Modifier::BOLD)),
        ]);
    };
    let label = if usize::from(width) < label.width() + 14 {
        match status.runtime {
            _ if status.reviewing => label,
            crate::domain::RuntimeStatus::Running => "Running",
            crate::domain::RuntimeStatus::Waiting { .. } => "Waiting",
            crate::domain::RuntimeStatus::Unknown if compact_status => "Unknown",
            _ => label,
        }
    } else {
        label
    };
    // Right-aligned labels already have leading padding. Reclaim it for long titles.
    let decorated = view.activity_animation.status_label(status, label);
    let label = decorated.trim_start().to_owned();
    let available = usize::from(width).saturating_sub(label.width() + 1);
    let mut clipped = String::new();
    let mut used = 0;
    if title.width() > available {
        for c in title.chars() {
            let size = c.width().unwrap_or(0);
            if used + size > available.saturating_sub(1) {
                break;
            }
            clipped.push(c);
            used += size;
        }
        if available > 0 {
            clipped.push('…');
        }
    } else {
        clipped = title;
    }
    let padding = usize::from(width).saturating_sub(clipped.width() + label.width());
    Line::from(vec![
        marker,
        gap,
        Span::styled(clipped, Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" ".repeat(padding)),
        Span::styled(
            label,
            Style::default()
                .fg(display_status_color(view, status))
                .add_modifier(Modifier::BOLD),
        ),
    ])
}

fn draw_search(frame: &mut Frame<'_>, browser: &Browser, view: &View, hits: &mut mouse::HitMap) {
    let area = frame.area();
    let inner = crate::modal::shell(
        frame,
        if browser.focus_root.is_some() {
            "Search within folder"
        } else {
            "Search sessions"
        },
        area.width
            .saturating_sub(if area.width >= 28 { 4 } else { 0 }),
        area.height
            .saturating_sub(if area.height >= 12 { 2 } else { 0 }),
    );
    draw_search_body(frame, inner, browser, view, hits, false);
}

fn displayed_folder(browser: &Browser, view: &View, displayed: Option<u64>) -> Option<PathBuf> {
    if view.drawer_visible() {
        if let Some(workspace) = &view.workspace.active {
            return Some(workspace.selected_path.clone());
        }
        return match &browser.folder {
            FolderFilter::Path(path) => Some(path.clone()),
            _ => None,
        };
    }
    let id = displayed?;
    let terminals = view.terminals.borrow();
    let session = terminals
        .open_terminals()
        .find(|session| session.id == id)?;
    match terminals.context_key(session, browser) {
        Some(key) => browser.terminal_session_folder(key).map(Path::to_path_buf),
        None => Some(session.folder.clone()),
    }
}

fn workspace_folder(browser: &Browser, view: &View) -> Option<PathBuf> {
    if let Some(workspace) = &view.workspace.active {
        return Some(workspace.selected_path.clone());
    }
    match &browser.folder {
        FolderFilter::Path(path) => Some(path.clone()),
        FolderFilter::All => view
            .terminals
            .borrow()
            .active_folder()
            .or_else(|| view.workspace_startup_folder.clone()),
        _ => None,
    }
}

fn workspace_search_scope<'a>(
    view: &'a View,
    folder: &'a FolderFilter,
    path: Option<&'a Path>,
) -> crate::search::Scope<'a> {
    if let Some(workspace) = &view.workspace.active {
        return crate::search::Scope::Workspace(workspace);
    }
    match folder {
        FolderFilter::Unknown | FolderFilter::Unlinked => crate::search::Scope::Group(folder),
        _ => crate::search::Scope::Folder(path),
    }
}

fn workspace_folder_navigation(
    rows: &[FolderPaneRow],
    current: Option<usize>,
    delta: isize,
    selectable: impl Fn(&&FolderPaneRow) -> bool,
) -> Option<&FolderPaneRow> {
    let last = rows.len().checked_sub(1)?;
    let target = current.map_or_else(
        || if delta == isize::MAX { last } else { 0 },
        |index| index.saturating_add_signed(delta).min(last),
    );
    if delta < 0 {
        rows[..=target]
            .iter()
            .rev()
            .find(&selectable)
            .or_else(|| rows[target..].iter().find(selectable))
    } else {
        rows[target..]
            .iter()
            .find(&selectable)
            .or_else(|| rows[..target].iter().rev().find(selectable))
    }
}

fn workspace_terminals(
    browser: &Browser,
    view: &View,
    results: &[crate::domain::SessionSummary],
) -> Vec<SessionTerminalRow> {
    if !view.workspace_search_visible() || !view.search_query.trim().is_empty() {
        return Vec::new();
    }
    let folder = workspace_folder(browser, view);
    let manager = view.terminals.borrow();
    manager
        .open_terminals()
        .filter(|terminal| {
            view.workspace.active.as_ref().map_or_else(
                || {
                    folder
                        .as_deref()
                        .is_some_and(|root| browser.path_in_subtree(&terminal.folder, root))
                },
                |workspace| browser.workspace_contains_path(workspace, &terminal.folder),
            ) && manager.conversation_key(terminal).is_none_or(|key| {
                !results.iter().any(|s| &s.key == key)
                    && (browser.include_archived
                        || !browser.saved_session(key).is_some_and(|s| s.archived))
            })
        })
        .map(|terminal| SessionTerminalRow {
            folder: terminal.folder.clone(),
            id: terminal.id,
            key: manager.conversation_key(terminal).cloned(),
            title: manager.display_title(terminal, browser),
            location: manager.terminal_location(terminal.id),
            status: manager.display_status(terminal, browser, &view.activity_animation),
        })
        .collect()
}

fn search_index(
    view: &View,
    results: &[crate::domain::SessionSummary],
    terminals: &[SessionTerminalRow],
) -> Option<usize> {
    terminals
        .iter()
        .position(|t| Some(t.id) == view.selected_session_terminal)
        .map(|i| i + results.len())
        .or_else(|| {
            results
                .iter()
                .position(|s| Some(&s.key) == view.search_selected.as_ref())
        })
        .or_else(|| {
            (view.search_selected.is_none() && view.selected_session_terminal.is_none())
                .then_some(0)
        })
}

type SearchRows = std::rc::Rc<Vec<crate::domain::SessionSummary>>;
type Families = std::rc::Rc<Vec<crate::subagents::Row>>;

struct WorkspaceRows {
    revision: u64,
    workspace: Option<crate::workspace::Workspace>,
    folder: FolderFilter,
    path: Option<PathBuf>,
    archived: bool,
    query: String,
    rows: SearchRows,
    families: Families,
}

fn search_rows(browser: &Browser, view: &View) -> SearchRows {
    search_presentation(browser, view, view.workspace_search_visible()).0
}

fn search_presentation(browser: &Browser, view: &View, workspace: bool) -> (SearchRows, Families) {
    if !workspace {
        return (
            browser.search_results(&view.search_query).into(),
            Families::default(),
        );
    }
    let folder = workspace_folder(browser, view);
    // Deep search completions can change matches without a catalog revision.
    let cacheable = browser.view_cache_enabled()
        && (!browser.deep_search || view.search_query.trim().is_empty());
    if cacheable
        && let Some(saved) = &*view.browser_rows.workspace.borrow()
        && saved.revision == browser.view_revision
        && saved.workspace == view.workspace.active
        && saved.folder == browser.folder
        && saved.path == folder
        && saved.archived == browser.include_archived
        && saved.query == view.search_query
    {
        return (saved.rows.clone(), saved.families.clone());
    }
    let scope = workspace_search_scope(view, &browser.folder, folder.as_deref());
    let sessions = browser.search_results_in(&view.search_query, scope);
    let families: Families = crate::subagents::workspace_layout(&sessions).into();
    let rows: SearchRows = order_sessions(sessions, &families).into();
    if cacheable {
        *view.browser_rows.workspace.borrow_mut() = Some(WorkspaceRows {
            revision: browser.view_revision,
            workspace: view.workspace.active.clone(),
            folder: browser.folder.clone(),
            path: folder,
            archived: browser.include_archived,
            query: view.search_query.clone(),
            rows: rows.clone(),
            families: families.clone(),
        });
    }
    (rows, families)
}

fn draw_workspace_sessions(
    frame: &mut Frame<'_>,
    area: Rect,
    browser: &Browser,
    view: &View,
    hits: &mut mouse::HitMap,
) {
    let controls =
        crate::modal::collect_controls(|| draw_search_body(frame, area, browser, view, hits, true));
    for (rect, control) in controls {
        hits.add(rect, mouse::Target::Dialog(DialogOwner::Search, control, 0));
    }
}

fn sessions_worktree(browser: &Browser, view: &View, cwd: Option<&Path>) -> Line<'static> {
    let Some(path) = cwd else {
        return Line::default();
    };
    let mut fallback = path;
    if let Some(mut checkout) = session_checkout(browser, path) {
        checkout.current &= !matches!(
            browser.folders.get(path),
            Some(
                crate::domain::FolderStatus::Unlinked
                    | crate::domain::FolderStatus::Inaccessible { .. }
            )
        );
        let branch = checkout.branch(Some(view));
        if !branch.spans.is_empty() {
            return branch;
        }
        if let Some(tree) = checkout.tree {
            fallback = &tree.path;
        }
    }
    Line::from(safe_text(
        &fallback
            .file_name()
            .unwrap_or(fallback.as_os_str())
            .to_string_lossy(),
    ))
}

fn sessions_search_controls(frame: &mut Frame<'_>, area: Rect, browser: &Browser, view: &View) {
    let toggle_label = if area.width >= 25 {
        " Deep search"
    } else if area.width >= 14 {
        " Deep"
    } else {
        ""
    };
    let toggle = format!(
        "[{}]{toggle_label}",
        if browser.deep_search { 'x' } else { ' ' }
    );
    let [field, toggle_area] =
        Layout::horizontal([Constraint::Min(1), Constraint::Length(toggle.len() as u16)])
            .spacing(1)
            .areas(area);
    let focused = view.search_control == 0;
    let label = if field.width >= 9 { "Search: " } else { "" };
    let width = usize::from(field.width).saturating_sub(label.len());
    let query = safe_text(&view.search_query);
    let length = unicode_width::UnicodeWidthStr::width(query.as_str());
    let offset = length.saturating_sub(width.saturating_sub(1));
    let mut line = Line::from(Span::styled(
        label,
        Style::default().fg(if focused { Color::Cyan } else { Color::Gray }),
    ));
    line.spans
        .extend(graph_viewport(vec![Span::raw(query)], offset, width).spans);
    // Keep the caret inside the field while animated rows repaint elsewhere.
    if focused && width > 0 {
        line.spans
            .push(Span::styled("▏", Style::default().fg(Color::Cyan)));
    }
    frame.render_widget(line, field);
    crate::modal::control(
        field,
        crate::modal::Control::Field(0, view.search_query.len()),
    );
    let style = if view.search_control == 3 {
        Style::default().fg(Color::Black).bg(Color::Cyan)
    } else {
        Style::default().fg(if browser.deep_search {
            Color::Green
        } else {
            Color::Gray
        })
    };
    frame.render_widget(Span::styled(toggle, style), toggle_area);
    crate::modal::control(toggle_area, crate::modal::Control::DeepSearch);
}

fn search_dialog_controls(
    frame: &mut Frame<'_>,
    inner: Rect,
    browser: &Browser,
    view: &View,
    show_progress: bool,
    can_open: bool,
) -> (Rect, Rect) {
    let compact = inner.height < 18;
    let short = inner.height < 12;
    let mode_height = if compact { 1 } else { 2 };
    let sections = Layout::vertical([
        Constraint::Length(u16::from(browser.focus_root.is_some())),
        Constraint::Length(if short { 1 } else { 3 }),
        Constraint::Length(mode_height),
        Constraint::Min(1),
        Constraint::Length(u16::from(show_progress)),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);
    if let Some(root) = &browser.focus_root {
        let scope = safe_text(&format!("Within: {}", root.display()));
        let clipped =
            unicode_width::UnicodeWidthStr::width(scope.as_str()) > usize::from(sections[0].width);
        let mut line = graph_viewport(
            vec![Span::raw(scope)],
            0,
            usize::from(sections[0].width.saturating_sub(u16::from(clipped))),
        );
        if clipped && sections[0].width > 0 {
            line.spans.push(Span::raw("…"));
        }
        frame.render_widget(Paragraph::new(line), sections[0]);
    }
    let mode_style = if view.search_control == 3 {
        Style::default()
            .fg(Color::Black)
            .bg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(if browser.deep_search {
                Color::Green
            } else {
                Color::Yellow
            })
            .add_modifier(Modifier::BOLD)
    };
    let instructions = if inner.width >= 70 {
        "   Tab selects · Space toggles · Ctrl+D shortcut"
    } else {
        " · Ctrl+D"
    };
    let mut mode_lines = vec![Line::from(vec![
        Span::styled(
            if browser.deep_search {
                "[x] Deep search: ON"
            } else {
                "[ ] Deep search: OFF"
            },
            mode_style,
        ),
        Span::raw(view.bindings.footer(browser, view, instructions)),
    ])];
    if !compact {
        mode_lines.push(Line::from(if inner.width < 70 {
            "Tab selects · Space toggles"
        } else if browser.deep_search {
            "Searches messages, plans, final replies, and metadata."
        } else {
            "Metadata only. Enable deep search to find conversation content."
        }));
    }
    crate::modal::control(
        Rect::new(
            sections[2].x,
            sections[2].y,
            sections[2].width.min(mode_lines[0].spans[0].width() as u16),
            sections[2].height.min(1),
        ),
        crate::modal::Control::DeepSearch,
    );
    if short {
        crate::modal::control(sections[1], crate::modal::Control::Field(0, 0));
        let text = safe_text(&format!("Search: {}", view.search_query));
        let width = usize::from(sections[1].width);
        let text_width = unicode_width::UnicodeWidthStr::width(text.as_str());
        let offset = text_width.saturating_sub(width.saturating_sub(1));
        frame.render_widget(
            Paragraph::new(graph_viewport(vec![Span::raw(text)], offset, width)),
            sections[1],
        );
        if view.search_control == 0 && sections[1].width > 0 && sections[1].height > 0 {
            frame.set_cursor_position((
                sections[1].x + text_width.min(width - 1) as u16,
                sections[1].y,
            ));
        }
    } else {
        crate::modal::text_field(
            frame,
            sections[1],
            "Search",
            &view.search_query,
            view.search_query.len(),
            view.search_control == 0,
            true,
        );
    }
    frame.render_widget(Paragraph::new(mode_lines), sections[2]);
    modal_actions(
        frame,
        sections[5],
        "Cancel",
        "Open",
        view.search_control,
        can_open,
        true,
    );
    frame.render_widget(
        Paragraph::new("↑/↓ results · Enter or click opens · Esc cancels"),
        sections[6],
    );
    (sections[3], sections[4])
}

fn draw_search_body(
    frame: &mut Frame<'_>,
    inner: Rect,
    browser: &Browser,
    view: &View,
    hits: &mut mouse::HitMap,
    workspace: bool,
) {
    let folder = workspace_folder(browser, view);
    let scope = if workspace {
        workspace_search_scope(view, &browser.folder, folder.as_deref())
    } else {
        crate::search::Scope::BrowserFocus
    };
    let compact = inner.height < 18;
    let show_progress = browser.deep_search && !view.search_query.trim().is_empty();
    let (results, families) = search_presentation(browser, view, workspace);
    let depths: Vec<_> = families.iter().map(|row| row.depth).collect();
    let prefixes = crate::subagents::tree_prefixes(&depths);
    let terminals = workspace_terminals(browser, view, &results);
    let (results_area, progress_area) = if workspace {
        let stacked = inner.width < 34 && inner.height >= 4;
        let [controls, results, progress, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(u16::from(show_progress)),
            Constraint::Length(if stacked { 2 } else { 1 }),
        ])
        .areas(inner);
        sessions_search_controls(frame, controls, browser, view);
        let buttons = [
            crate::modal::Button {
                action: (),
                label: "New session",
                enabled: folder.is_some() && !creation_sources(browser).is_empty(),
                primary: true,
            },
            crate::modal::Button {
                action: (),
                label: "New worktree",
                enabled: worktree_unavailable(browser, view).is_none(),
                primary: true,
            },
        ];
        let selected = view.search_control.checked_sub(6);
        if stacked {
            for (i, button) in buttons.iter().enumerate() {
                let focused = selected == Some(i);
                let label = if button.width(focused) <= usize::from(footer.width) {
                    button.label
                } else {
                    ["New", "Tree"][i]
                };
                let span = button.labeled_span(focused, label);
                let width = footer.width.min(span.width() as u16);
                let area = Rect::new(footer.right() - width, footer.y + i as u16, width, 1)
                    .intersection(footer);
                frame.render_widget(span, area);
                if button.enabled {
                    crate::modal::control(area, crate::modal::Control::Button(i, button.label));
                }
            }
        } else {
            let labels: &[&str] = if footer.width >= 34 {
                &[]
            } else {
                &["New", "Tree"]
            };
            crate::modal::buttons_with_labels(frame, footer, &buttons, selected, labels);
        }
        (results, progress)
    } else {
        search_dialog_controls(
            frame,
            inner,
            browser,
            view,
            show_progress,
            !results.is_empty(),
        )
    };
    if show_progress {
        frame.render_widget(
            Paragraph::new(crate::search::progress_in(browser, scope)),
            progress_area,
        );
    }
    const AGE_WIDTH: u16 = 4;
    let bordered = !workspace && results_area.height >= 4;
    let result_block = if bordered {
        block("Results", false)
    } else {
        Block::default()
    }
    .padding(ratatui::widgets::Padding::horizontal(1));
    if results.is_empty() && terminals.is_empty() {
        view.search_page.borrow_mut().clear();
        frame.render_widget(
            Paragraph::new(
                if browser.loading()
                    || (browser.deep_search
                        && !view.search_query.trim().is_empty()
                        && crate::search::pending_in(browser, scope))
                {
                    "Searching…"
                } else {
                    "No matching sessions"
                },
            )
            .block(result_block),
            results_area,
        );
        return;
    }
    let index = search_index(view, &results, &terminals);
    let body = result_block.inner(results_area);
    let show_age = body.width >= if workspace { 28 } else { AGE_WIDTH + 5 };
    let result_block = if !workspace && show_age && (bordered || body.height > 1) {
        result_block.title_top(Line::from(" Age ").right_aligned())
    } else {
        result_block
    };
    let body = result_block.inner(results_area);
    let result_height = usize::from(body.height);
    if workspace && !results.is_empty() && body.width > 0 && result_height > 0 {
        view.session_rows_drawn.set(true);
    }
    let title_width = body
        .width
        .saturating_sub(2 + if show_age { AGE_WIDTH + 1 } else { 0 });
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64);
    if show_age && result_height > 0 {
        view.search_age_deadline.set(
            results
                .iter()
                .filter(|session| session.updated_at > 0)
                .map(|session| age_delay(session.updated_at, now))
                .min()
                .map(|seconds| std::time::Instant::now() + Duration::from_secs(seconds)),
        );
    }
    let row_width = usize::from(body.width.saturating_sub(2));
    let row_prefix = |index: usize| prefixes.get(index).map_or("", String::as_str);
    let workspace_line = |s: &crate::domain::SessionSummary, prefix: &str, location| {
        let status = browser.display_status(&s.key, browser.runtime_status(&s.key));
        let mut status_span = git_session_status_span(view, status);
        if status.runtime == crate::domain::RuntimeStatus::Unknown
            && !status.reviewing
            && !status.finished
            && location == SessionLocation::Unmarked
        {
            status_span.content = "  Unknown".into();
        }
        let [marker, gap] = session_indicator(view, location);
        let label = format!(
            "{}{}",
            if s.archived { "[archived] " } else { "" },
            safe_text(&s.title)
        );
        let [status, title] = conversation_spans(status_span, &label, 0);
        let mut line = Line::from(vec![
            Span::raw(prefix.to_owned()),
            marker,
            gap,
            status,
            title,
        ]);
        let notice = Line::from(session_folder_notices(browser, s, "Folder changed"));
        if notice.width() > 0 {
            let available = if show_age {
                session_title_column_width(row_width)
            } else {
                row_width
            };
            line = clip_folder_line(
                line,
                available.saturating_sub(notice.width() + 1),
                Style::default(),
            );
            line.spans.push(Span::raw(" "));
            line.spans.extend(notice.spans);
        }
        session_columns(
            line,
            row_width,
            show_age.then(|| compact_age(s.updated_at, now)),
            || sessions_worktree(browser, view, s.cwd.as_deref()),
        )
    };
    let target = |i: usize| {
        if let Some(session) = results.get(i) {
            if workspace {
                if open_session_worktree_end(row_width).is_some()
                    && let Some(cwd) = &session.cwd
                    && let Some(checkout) = session_checkout(browser, cwd)
                {
                    view.search_repositories
                        .borrow_mut()
                        .insert(checkout.inventory.common_dir.clone());
                }
                mouse::Target::Session(session.key.clone())
            } else {
                mouse::Target::Search(session.key.clone())
            }
        } else {
            mouse::Target::TerminalRow(terminals[i - results.len()].id)
        }
    };
    let surface = if workspace {
        mouse::Surface::Sessions
    } else {
        mouse::Surface::Search
    };
    let track = if bordered {
        scrollbar::inside_border_track(results_area, body)
    } else {
        scrollbar::border_track(results_area, body)
    };
    frame.render_widget(result_block, results_area);
    let selection_hidden = workspace && view.search_control != 4;
    let symbol = if selection_hidden { "  " } else { "> " };
    let highlight = if selection_hidden {
        Style::default()
    } else {
        selection_style(
            matches!(view.search_control, 0 | 4),
            view.terminal_background,
        )
    };
    // Plain workspace results occupy exactly one line. Avoid building styled
    // widgets outside the viewport. Excerpts and stop feedback retain the
    // variable-height layout below.
    let total = results.len() + terminals.len();
    let single = workspace && !show_progress && view.stop_rows.is_empty() && result_height > 0;
    let manual = hits.offsets.get(surface);
    let first = if single {
        let last = total.saturating_sub(result_height);
        let mut top = view.search_offset.get().min(last);
        if let Some(i) = index {
            top = top.min(i).max((i + 1).saturating_sub(result_height));
        }
        if manual.is_none() {
            view.search_offset.set(top);
        }
        manual.unwrap_or(top).min(last)
    } else {
        0
    };
    let end = if single {
        total.min(first + result_height)
    } else {
        total
    };
    let mut open_item = None;
    let mut items: Vec<_> = results
        .iter()
        .enumerate()
        .take(end)
        .skip(first)
        .map(|(index, s)| {
            let prefix = row_prefix(index);
            let location = view.terminals.borrow().session_location(&s.key);
            if workspace && location == SessionLocation::Here {
                open_item = Some(index);
            }
            if let Some(feedback) = view.stop_rows.get(&s.key) {
                let indicator = session_indicator(view, location);
                let [marker, gap] = indicator;
                let mut lines = feedback.lines(
                    vec![Span::raw(prefix.to_owned()), marker, gap],
                    &safe_text(&s.title),
                    usize::from(body.width.saturating_sub(2)),
                );
                lines.truncate(result_height.max(1));
                return ListItem::new(lines);
            }
            if workspace {
                let mut lines = vec![workspace_line(s, prefix, location)];
                if result_height > 1
                    && let Some(excerpt) = crate::search::excerpt(browser, s, &view.search_query)
                {
                    lines.push(Line::from(excerpt));
                }
                return ListItem::new(lines);
            }
            let mut title = session_title(
                view,
                s,
                browser.display_status(&s.key, browser.runtime_status(&s.key)),
                title_width,
                show_age,
            );
            if show_age {
                let width = usize::from(title_width);
                if title.width() > width {
                    title = graph_viewport(title.spans, 0, width).style(title.style);
                }
                let age = ellipsize(compact_age(s.updated_at, now), usize::from(AGE_WIDTH));
                title.spans.push(Span::raw(format!(
                    "{age:>width$}",
                    width = width - title.width() + 1 + usize::from(AGE_WIDTH),
                )));
            }
            let mut lines = vec![
                title,
                Line::from(s.cwd.as_ref().map_or_else(
                    || "Unknown folder".into(),
                    |path| safe_text(&path.display().to_string()),
                )),
            ];
            if let Some(excerpt) = crate::search::excerpt(browser, s, &view.search_query) {
                lines.push(Line::from(excerpt));
            }
            if !compact {
                lines.push(Line::default());
            }
            lines.truncate(result_height.max(1));
            ListItem::new(lines)
        })
        .collect();
    items.extend(
        terminals
            .iter()
            .enumerate()
            .take(end.saturating_sub(results.len()))
            .skip(first.saturating_sub(results.len()))
            .map(|(i, t)| {
                if workspace && t.location == SessionLocation::Here {
                    open_item = Some(results.len() + i);
                }
                let [marker, gap] = session_indicator(view, t.location);
                if let Some(feedback) = t.key.as_ref().and_then(|key| view.stop_rows.get(key)) {
                    return ListItem::new(feedback.lines(
                        vec![marker, gap],
                        &t.title,
                        usize::from(body.width.saturating_sub(2)),
                    ));
                }
                let [status, title] = conversation_spans(t.status.clone(), &t.title, 0);
                ListItem::new(session_columns(
                    Line::from(vec![marker, gap, status, title]),
                    row_width,
                    show_age.then(|| "—".into()),
                    || sessions_worktree(browser, view, Some(&t.folder)),
                ))
            }),
    );
    if single {
        let mut page = view.search_page.borrow_mut();
        page.height = result_height;
        if page.starts.len() != total || page.starts.last() != total.checked_sub(1).as_ref() {
            page.starts = (0..total).collect();
        }
        let selected = index
            .filter(|&i| (first..end).contains(&i))
            .map(|i| i - first);
        frame.render_stateful_widget(
            List::new(items)
                .highlight_spacing(ratatui::widgets::HighlightSpacing::Always)
                .highlight_style(highlight)
                .highlight_symbol(symbol),
            body,
            &mut ListState::default().with_selected(selected),
        );
        for i in first..end {
            let y = i - first;
            hits.row(body, y, 1, target(i));
            if let Some(session) = results.get(i)
                && view
                    .activity_animation
                    .supports(browser.runtime_status(&session.key))
            {
                let title = workspace_line(
                    session,
                    row_prefix(i),
                    view.terminals.borrow().session_location(&session.key),
                );
                view.activity_animation.mark(
                    &title,
                    Rect::new(body.x + 2, body.y + y as u16, title_width, 1),
                    0,
                    i,
                );
            }
            if open_item == Some(i) && (selection_hidden || index != Some(i)) && body.width > 0 {
                view.open_highlight.row.set(Some(Rect::new(
                    body.x,
                    body.y + y as u16,
                    body.width,
                    1,
                )));
            }
        }
        hits.bar(
            frame,
            mouse::ListViewport::new(body, track, surface),
            total,
            result_height,
            first,
        );
        return;
    }
    let lines = scrollbar::ListLines::new(&items);
    let mut state = ListState::default()
        .with_offset(view.search_offset.get())
        .with_selected(index);
    view.search_page
        .borrow_mut()
        .set_items(result_height, &items);
    if !hits.manual_list(
        frame,
        mouse::ListViewport::new(body, track, surface).with_symbol(symbol),
        &items,
        index,
        highlight,
        |i| Some(target(i)),
    ) {
        frame.render_stateful_widget(
            List::new(items)
                .highlight_style(highlight)
                .highlight_symbol(symbol),
            body,
            &mut state,
        );
        view.search_offset.set(state.offset());
        let top = lines.top(state.offset());
        for i in state.offset()..results.len() + terminals.len() {
            let y = lines.top(i) - top;
            if lines.top(i + 1) - top > usize::from(body.height) {
                break;
            }
            hits.row(body, y, lines.top(i + 1) - lines.top(i), target(i));
            let Some(session) = results.get(i) else {
                continue;
            };
            let status = browser.runtime_status(&session.key);
            if view.activity_animation.supports(status) {
                let title = if workspace {
                    workspace_line(
                        session,
                        row_prefix(i),
                        view.terminals.borrow().session_location(&session.key),
                    )
                } else {
                    session_title(
                        view,
                        session,
                        browser.display_status(&session.key, status),
                        title_width,
                        show_age,
                    )
                };
                view.activity_animation.mark(
                    &title,
                    Rect::new(body.x + 2, body.y + y as u16, title_width, 1),
                    0,
                    lines.top(i),
                );
            }
        }
        hits.bar(
            frame,
            mouse::ListViewport::new(body, track, surface),
            lines.total(),
            usize::from(body.height),
            lines.top(state.offset()),
        );
    }
    if let Some(i) = open_item.filter(|&i| selection_hidden || index != Some(i)) {
        let top = hits
            .offsets
            .get(surface)
            .map_or(lines.top(state.offset()), |top| {
                top.min(lines.total().saturating_sub(result_height))
            });
        view.open_highlight.list_item(i, &lines, top, body);
    }
}

pub(crate) fn ellipsize(mut text: String, width: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;

    if width == 0 {
        return String::new();
    }
    if text.width() <= width {
        return text;
    }
    let mut available = width - 1;
    let mut end = 0;
    for grapheme in text.graphemes(true) {
        let Some(remaining) = available.checked_sub(grapheme.width()) else {
            break;
        };
        available = remaining;
        end += grapheme.len();
    }
    text.truncate(end);
    text.push('…');
    text
}

/// Slice terminal columns without splitting graphemes or wide glyphs.
fn graph_viewport(spans: Vec<Span<'static>>, offset: usize, width: usize) -> Line<'static> {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    let end = offset.saturating_add(width);
    let mut column = 0;
    let mut clipped = Vec::new();
    for span in spans {
        let mut text = String::new();
        for grapheme in span.content.graphemes(true) {
            let next = column + grapheme.width();
            if column >= end {
                break;
            }
            if next > offset {
                if column >= offset && next <= end {
                    text.push_str(grapheme);
                } else {
                    text.push_str(&" ".repeat(next.min(end).saturating_sub(column.max(offset))));
                }
            }
            column = next;
        }
        if !text.is_empty() {
            clipped.push(Span::styled(text, span.style));
        }
        if column >= end {
            break;
        }
    }
    Line::from(clipped)
}

/// Draw connectors from the complete displayed hierarchy, including projected
/// worktrees. Filesystem parents and viewport boundaries are not tree endings.
fn folder_tree_prefixes(rows: &[FolderPaneRow]) -> Vec<String> {
    crate::subagents::tree_prefixes(&rows.iter().map(FolderPaneRow::depth).collect::<Vec<_>>())
}

#[cfg(test)]
fn folder_tree_labels(rows: &[FolderPaneRow]) -> Vec<String> {
    folder_tree_prefixes(rows)
        .into_iter()
        .zip(rows)
        .map(|(prefix, row)| prefix + &row.text())
        .collect()
}

fn folder_name_style(row: &FolderRow) -> Style {
    use crate::domain::RuntimeStatus;

    let counts = &row.status_counts;
    let status = if counts.waiting > 0 {
        RuntimeStatus::Waiting {
            approval: false,
            input: false,
        }
    } else if counts.error > 0 {
        RuntimeStatus::Error
    } else if counts.reviewing > 0 {
        return Style::default().fg(crate::activity_animation::REVIEWING);
    } else if counts.finished > 0 {
        return Style::default().fg(crate::activity_animation::LAVENDER);
    } else if counts.running > 0 {
        RuntimeStatus::Running
    } else if counts.idle > 0 {
        RuntimeStatus::Idle
    } else {
        RuntimeStatus::Unknown
    };
    activity_color(status).map_or_else(Style::default, |color| Style::default().fg(color))
}

fn folder_tree_name(view: &View, row: &FolderRow, prefix: String, style: Style) -> Line<'static> {
    let mut spans = vec![Span::styled(prefix, Style::default().fg(Color::White))];
    let safe_label = safe_text(&row.label);
    let (name, dirty) = safe_label
        .strip_suffix(" *")
        .map_or((safe_label.as_str(), false), |s| (s, true));
    let mut name = name;
    if let Some(checkout) = &row.checkout {
        if checkout.linked {
            name = name
                .strip_prefix(crate::git::WORKTREE_MARKER)
                .unwrap_or(name);
        }
        let glyph = checkout
            .status
            .as_ref()
            .map(|status| branch_glyph(Some(view), status))
            .or_else(|| {
                checkout.linked.then(|| {
                    Span::styled("◇", Style::default().fg(crate::git_render::WORKTREE_COLOR))
                })
            });
        if let Some(glyph) = glyph {
            spans.extend([glyph, Span::raw(" ")]);
        }
    }
    spans.push(Span::styled(name.to_owned(), style));
    if dirty {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            "*",
            Style::default().fg(crate::git_render::DIRTY_COLOR),
        ));
    }
    Line::from(spans)
}

fn clip_folder_line(mut line: Line<'static>, width: usize, ellipsis_style: Style) -> Line<'static> {
    if width == 0 {
        return Line::default();
    }
    if line.width() > width {
        line = graph_viewport(line.spans, 0, width - 1);
        line.spans.push(Span::styled("…", ellipsis_style));
    }
    line
}

fn folder_conversation_line(
    prefix: String,
    indicator: [Span<'static>; 2],
    status: Span<'static>,
    title: &str,
    count: usize,
    width: usize,
    feedback: Option<&stop_rows::Feedback>,
) -> Line<'static> {
    let mut spans = vec![Span::raw(prefix)];
    spans.extend(indicator);
    if let Some(feedback) = feedback {
        let indent: usize = spans.iter().map(Span::width).sum();
        spans.extend(feedback.spans(title, width.saturating_sub(indent)));
    } else {
        spans.extend(conversation_spans(status, title, count));
    }
    clip_folder_line(Line::from(spans), width, Style::default())
}

fn folder_title(browser: &Browser, width: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    let title = "Type to filter";
    match &browser.focus_root {
        Some(root) => format!(
            "{title} · {}",
            path_suffix(root, usize::from(width).saturating_sub(title.width() + 3))
        ),
        None => title.into(),
    }
}

pub(crate) fn path_suffix(path: &std::path::Path, width: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    if width == 0 {
        return String::new();
    }
    let path = safe_text(&path.display().to_string());
    let path_width = path.width();
    if path_width <= width {
        return path;
    }
    let remaining = width.saturating_sub(1);
    let suffix = graph_viewport(vec![Span::raw(path)], path_width - remaining, remaining);
    format!("…{suffix}")
}

fn draw_session_frame(
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    focused: bool,
    view: &View,
    _hits: &mut mouse::HitMap,
) -> Rect {
    use unicode_width::UnicodeWidthStr;

    let short = view.bindings.hint("actions.open", "?");
    let full_hint = format!("{short} Actions");
    let hint = if !focused || area.width < 12 {
        ""
    } else if usize::from(area.width) >= title.width() + full_hint.width() + 3 {
        full_hint.as_str()
    } else if short.width() <= usize::from(area.width) {
        short.as_str()
    } else {
        "Actions"
    };
    let title_width =
        usize::from(area.width).saturating_sub(2 + hint.width() + usize::from(!hint.is_empty()));
    let title = if title.width() > title_width {
        let mut clipped = graph_viewport(
            vec![Span::raw(title.to_owned())],
            0,
            title_width.saturating_sub(1),
        );
        if title_width > 0 {
            clipped.spans.push(Span::raw("…"));
        }
        clipped
    } else {
        Line::from(title)
    };
    let frame_width = area.width.min(title.width() as u16 + 2);
    let border = workspace_block(focused)
        .borders(Borders::LEFT | Borders::TOP)
        .title(title)
        .padding(ratatui::widgets::Padding::new(0, 0, 1, 0));
    let inner = border.inner(area);
    frame.render_widget(
        border,
        Rect {
            width: frame_width,
            ..area
        },
    );
    if !hint.is_empty() && area.height > 0 {
        let width = (hint.width() as u16).min(area.width);
        view.actions_hit
            .set(Rect::new(area.right() - width, area.y, width, 1));
        frame.render_widget(
            Paragraph::new(hint).style(Style::default().fg(Color::Cyan)),
            Rect::new(area.right() - width, area.y, width, 1),
        );
    }
    inner
}

#[cfg(test)]
fn seed_workspace(browser: &Browser, view: &mut View) {
    let root = match &browser.folder {
        FolderFilter::Path(path) => path.clone(),
        _ => PathBuf::from("/tmp"),
    };
    view.workspace.active = Some(crate::workspace::Workspace::for_test(
        root,
        selected_git_repository(browser).cloned(),
    ));
}

#[cfg(test)]
fn selected_workspace_view(browser: &Browser, tab: usize) -> View {
    let mut view = View::default();
    seed_workspace(browser, &mut view);
    view.show_workspace_tab(tab);
    view.search_control = 4;
    view
}

#[cfg(test)]
fn draw_pane(frame: &mut Frame<'_>, area: Rect, pane: usize, browser: &Browser, view: &View) {
    draw_pane_targets(
        frame,
        area,
        pane,
        browser,
        view,
        &mut mouse::HitMap::default(),
    );
}

fn draw_pane_targets(
    frame: &mut Frame<'_>,
    area: Rect,
    pane: usize,
    browser: &Browser,
    view: &View,
    hits: &mut mouse::HitMap,
) {
    match pane {
        0 if view.project_filter.active() => project_filter::draw(
            frame,
            area,
            &browser.project_results(&view.project_filter.query),
            view,
            hits,
        ),
        0 => {
            let folders = view.folder_rows(browser);
            let selected = view.folder_selection(browser, &folders);
            let block = Block::default().title(folder_title(browser, area.width));
            let list_body = block.inner(area);
            let visible_rows = usize::from(list_body.height);
            let scrolling = folders.len() > visible_rows;
            let list_area = Rect {
                width: list_body.width.saturating_sub(u16::from(scrolling)),
                ..list_body
            };
            let width = usize::from(list_area.width.saturating_sub(2));
            let prefixes = folder_tree_prefixes(&folders);
            let folder_line = |row: &FolderPaneRow, prefix: &str| match row {
                FolderPaneRow::Folder(row) => {
                    let style = folder_name_style(row);
                    let name = folder_tree_name(view, row, prefix.to_owned(), style);
                    clip_folder_line(name, width, style)
                }
                FolderPaneRow::OpenTerminals { .. } => clip_folder_line(
                    Line::from(format!("{prefix}Open terminals…")),
                    width,
                    Style::default(),
                ),
                FolderPaneRow::Conversation {
                    key,
                    title,
                    status,
                    family,
                    ..
                } => folder_conversation_line(
                    prefix.to_owned(),
                    session_indicator(view, view.terminals.borrow().session_location(key)),
                    git_session_status_span(view, browser.display_status(key, *status)),
                    title,
                    family.count,
                    width,
                    view.stop_rows.get(key),
                ),
            };
            let items: Vec<_> = folders
                .iter()
                .zip(&prefixes)
                .map(|(row, prefix)| {
                    let item = ListItem::new(folder_line(row, prefix));
                    if view.chooser_open() && !row.workspace_cursor_target(browser) {
                        item.style(Style::default().add_modifier(Modifier::DIM))
                    } else {
                        item
                    }
                })
                .collect();
            frame.render_widget(block, area);
            // Keep the selection centered in the available tree rows.
            view.folder_page_size.set(visible_rows);
            let top = selected
                .filter(|_| visible_rows > 0)
                .map(|index| {
                    index
                        .saturating_sub(visible_rows / 2)
                        .min(folders.len().saturating_sub(visible_rows))
                })
                .unwrap_or(0);
            let top = view
                .mouse_scroll
                .get(mouse::Surface::Folders)
                .or(view.mouse_folder_top)
                .unwrap_or(top)
                .min(folders.len().saturating_sub(visible_rows));
            let mut state = ListState::default()
                .with_offset(top)
                .with_selected(selected.filter(|i| {
                    view.mouse_scroll.get(mouse::Surface::Folders).is_none()
                        || (top..top + visible_rows).contains(i)
                }));
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_style(selection_style(
                        view.context() == pane && !view.workspace_actions_focused(),
                        view.terminal_background,
                    ))
                    .highlight_spacing(HighlightSpacing::Always)
                    .highlight_symbol("> "),
                list_area,
                &mut state,
            );
            view.folder_top.set(state.offset());
            for (y, row) in folders
                .iter()
                .skip(state.offset())
                .take(visible_rows)
                .enumerate()
            {
                if let FolderPaneRow::Conversation { key, .. } = row
                    && state.selected() != Some(y + state.offset())
                    && view.terminals.borrow().session_location(key) == SessionLocation::Here
                {
                    view.open_highlight.row.set(Some(Rect::new(
                        list_area.x,
                        list_area.y + y as u16,
                        list_area.width,
                        1,
                    )));
                }
                let target = mouse::folder_target(row);
                if matches!(row, FolderPaneRow::Folder(_)) || !view.chooser_open() {
                    hits.row(list_area, y, 1, target.clone());
                }
                if let FolderPaneRow::Folder(folder) = row
                    && folder.has_children
                    && list_area.width >= 2
                {
                    let cell = Rect::new(list_area.x + 1, list_area.y + y as u16, 1, 1);
                    let expanded = matches!(&folder.filter,FolderFilter::Path(p) if browser.expanded.contains(p));
                    frame.render_widget(Paragraph::new(if expanded { "▾" } else { "▸" }), cell);
                    hits.add(cell, mouse::Target::Disclosure(folder.filter.clone()));
                }
                if let FolderPaneRow::Conversation { family, .. } = row
                    && family.count > 0
                    && list_area.width >= 2
                {
                    let cell = Rect::new(list_area.x + 1, list_area.y + y as u16, 1, 1);
                    frame.render_widget(Paragraph::new(family.disclosure()), cell);
                    if !view.chooser_open() {
                        hits.add(cell, mouse::Target::Subagents(Box::new(target)));
                    }
                }
            }
            if view.activity_animation.enabled() && width > 0 {
                for (y, (row, prefix)) in folders
                    .iter()
                    .zip(&prefixes)
                    .skip(state.offset())
                    .take(usize::from(list_area.height))
                    .enumerate()
                {
                    view.activity_animation.mark(
                        &folder_line(row, prefix),
                        Rect::new(list_area.x + 2, list_area.y + y as u16, width as u16, 1),
                        0,
                        state.offset() + y,
                    );
                }
            }
            hits.bar(
                frame,
                mouse::ListViewport::new(
                    list_area,
                    scrollbar::border_track(area, list_body),
                    mouse::Surface::Folders,
                ),
                folders.len(),
                visible_rows,
                state.offset(),
            );
        }
        1 => {
            let drawer_visible = view.drawer_visible();
            let focused = view.context() == 1;
            let label = view
                .terminals
                .borrow()
                .active_context_folder(browser)
                .and_then(|folder| {
                    crate::inline_terminal::WorktreeLabel::for_folder(browser, folder)
                });
            if !view.drawer_open
                && view.terminals.borrow_mut().draw_with_worktree(
                    frame,
                    area,
                    view.terminal_focused(),
                    drawer_visible,
                    label.as_ref(),
                    None,
                )
            {
                if focused && !view.git_details_focused {
                    draw_action_hint(frame, area, view.terminal_focused(), false, view);
                }
                return;
            }
            let preview = preview_session(browser, view);
            let mut preview_state = view.session_preview.borrow_mut();
            if let Some(session) = &preview {
                if preview_state.key.as_ref() == Some(&session.key) {
                    let border = pane_block("Codex preview · Enter to interact", false);
                    let inner = border.inner(area);
                    preview_state.terminals.area = inner;
                    if preview_state.terminals.draw(frame, inner, false, false) {
                        hits.add(
                            preview_state.terminals.area,
                            mouse::Target::Preview(session.key.clone()),
                        );
                        frame.render_widget(border, area);
                        if focused && !view.git_details_focused {
                            draw_action_hint(frame, area, false, false, view);
                        }
                        return;
                    }
                }
            }
            let rows = if let Some(session) = &preview {
                let mut sessions: Vec<_> = browser
                    .all()
                    .into_iter()
                    .filter(|s| {
                        s.cwd == session.cwd
                            && (!s.archived || browser.include_archived || s.key == session.key)
                    })
                    .collect();
                if !sessions.iter().any(|s| s.key == session.key) {
                    sessions.push(session.clone());
                }
                std::rc::Rc::new(SessionRows::new(browser, std::sync::Arc::new(sessions)))
            } else {
                view.session_rows(browser)
            };
            let terminals = if preview.is_none() {
                session_terminal_rows(browser, view, &rows.listed)
            } else {
                Vec::new()
            };
            let sessions = &rows.visible;
            let families = &rows.families;
            let count = sessions.len() + terminals.len();
            let selected = preview
                .as_ref()
                .map(|s| &s.key)
                .or(browser.selected.as_ref());
            let preview_notice = safe_text(&preview_state.notice);
            let scope = preview
                .as_ref()
                .map(|session| {
                    format!(
                        "Sessions · {} · {}",
                        session
                            .cwd
                            .as_ref()
                            .map(|p| safe_text(&p.display().to_string()))
                            .unwrap_or_else(|| "Unknown folder".into()),
                        if preview_state.key.as_ref() == Some(&session.key) {
                            if preview_state.notice.is_empty() {
                                "Loading preview…"
                            } else {
                                &preview_notice
                            }
                        } else {
                            "Preview"
                        }
                    )
                })
                .unwrap_or_else(|| browser.scope_label());
            let body = draw_session_frame(frame, area, &scope, focused, view, hits);
            if count == 0 {
                draw_empty_sessions(frame, body, browser, focused, hits);
                return;
            }
            let create_rows = usize::from(preview.is_none() && can_create(browser));
            let create_selected = create_rows > 0 && view.session_create_selected(browser);
            let total_rows = (count + create_rows) * 3;
            let visible_rows = usize::from(body.height);
            // Reserve space for the indicator and essential status labels in tiny panes.
            let right_padding = area
                .width
                .saturating_sub(14)
                .min(2)
                .max(u16::from(total_rows > visible_rows));
            let inner = Rect {
                width: body.width.saturating_sub(right_padding),
                ..body
            };
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                .min(i64::MAX as u64) as i64;
            let manager = view.terminals.borrow();
            let title_line = |session: &crate::domain::SessionSummary,
                              family: crate::subagents::Row| {
                let mut prefix = " ".repeat(family.indent());
                if family.group.count > 0 {
                    prefix.push_str(family.group.disclosure());
                    prefix.push(' ');
                } else if family.in_family() {
                    prefix.push_str("  ");
                }
                let width = inner
                    .width
                    .saturating_sub(2 + prefix.chars().count() as u16);
                let (title, status) = if let Some(terminal) = manager
                    .open_terminals()
                    .find(|terminal| terminal.resume_key() == Some(&session.key))
                {
                    (
                        manager.display_title(terminal, browser),
                        manager.conversation_status(terminal, browser),
                    )
                } else {
                    (
                        safe_text(&session.title),
                        browser.runtime_status(&session.key),
                    )
                };
                let status = browser.display_status(&session.key, status);
                let indicator = session_indicator(view, manager.session_location(&session.key));
                let mut line = if family.in_family() {
                    let count = if family.group.count > 0 {
                        format!(" [{}]", family.group.count)
                    } else {
                        String::new()
                    };
                    let archived = if session.archived { "[archived] " } else { "" };
                    let [marker, gap] = indicator;
                    graph_viewport(
                        vec![
                            marker,
                            gap,
                            git_session_status_span(view, status),
                            Span::raw(format!(" · {archived}")),
                            Span::styled(title, Style::default().add_modifier(Modifier::BOLD)),
                            Span::raw(count),
                        ],
                        0,
                        usize::from(width),
                    )
                } else {
                    session_label(
                        view,
                        indicator,
                        &title,
                        session.archived,
                        status,
                        width,
                        false,
                    )
                };
                if !prefix.is_empty() {
                    line.spans
                        .insert(0, Span::styled(prefix, Style::default().fg(Color::Cyan)));
                }
                (line, status.runtime)
            };
            let create_item = (create_rows > 0).then(|| {
                use unicode_width::UnicodeWidthStr;

                let width = usize::from(inner.width.saturating_sub(2));
                let label = [CREATE_SESSION_LIST_LABEL, "[ New session · n ]"]
                    .into_iter()
                    .find(|label| label.width() <= width)
                    .unwrap_or("[ n New ]");
                ListItem::new(vec![
                    Line::default(),
                    Line::from(label).centered(),
                    Line::default(),
                ])
            });
            let items: Vec<_> = sessions
                .iter()
                .zip(families)
                .map(|(s, family)| {
                    if let Some(feedback) = view.stop_rows.get(&s.key) {
                        let mut prefix = " ".repeat(family.indent());
                        if family.group.count > 0 {
                            prefix.push_str(family.group.disclosure());
                            prefix.push(' ');
                        } else if family.in_family() {
                            prefix.push_str("  ");
                        }
                        let mut lead = vec![Span::raw(prefix)];
                        lead.extend(session_indicator(view, manager.session_location(&s.key)));
                        let mut lines = feedback.lines(
                            lead,
                            &safe_text(&s.title),
                            usize::from(inner.width.saturating_sub(2)),
                        );
                        lines.resize(3, Line::default());
                        return ListItem::new(lines);
                    }
                    ListItem::new(vec![
                        title_line(s, *family).0,
                        {
                            let mut metadata =
                                if manager.session_location(&s.key) == SessionLocation::Elsewhere {
                                    Line::from("Open elsewhere · Enter → Open · Del → Stop")
                                } else if manager.owns(&s.key) {
                                    Line::from("Open here · Enter → Open · Del → Stop")
                                } else {
                                    session_metadata(browser, s, now)
                                };
                            if family.in_family() {
                                metadata
                                    .spans
                                    .insert(0, Span::raw(" ".repeat(family.indent() + 2)));
                            }
                            metadata
                        },
                        Line::default(),
                    ])
                })
                .chain(terminals.iter().map(|terminal| {
                    let [marker, gap] = session_indicator(view, terminal.location);
                    if let Some(feedback) = terminal
                        .key
                        .as_ref()
                        .and_then(|key| view.stop_rows.get(key))
                    {
                        let mut lines = feedback.lines(
                            vec![marker, gap],
                            &terminal.title,
                            usize::from(inner.width.saturating_sub(2)),
                        );
                        lines.resize(3, Line::default());
                        return ListItem::new(lines);
                    }
                    ListItem::new(vec![
                        Line::from(vec![
                            marker,
                            gap,
                            Span::styled(
                                terminal.title.clone(),
                                Style::default().add_modifier(Modifier::BOLD),
                            ),
                        ]),
                        Line::from(vec![terminal.status.clone(), Span::raw(" · Enter Open")]),
                        Line::default(),
                    ])
                }))
                .chain(create_item)
                .collect();
            let mut state = ListState::default()
                .with_offset(view.session_offset.get())
                .with_selected(if preview.is_some() {
                    sessions.iter().position(|s| Some(&s.key) == selected)
                } else if create_selected {
                    Some(count)
                } else {
                    session_choice_index(browser, view, sessions, &terminals)
                });
            view.session_rows_drawn
                .set(inner.height > 0 && inner.width > 0);
            view.session_page_size.set(visible_rows / 3);
            let mut highlight = selection_style(focused, view.terminal_background);
            if create_selected {
                highlight = highlight.remove_modifier(Modifier::BOLD);
                if focused && view.terminal_background.is_none() {
                    highlight = highlight.add_modifier(Modifier::REVERSED);
                }
            }
            let symbol = if create_selected { "  " } else { "> " };
            let viewport = mouse::ListViewport::new(
                inner,
                scrollbar::border_track(body, body),
                mouse::Surface::Sessions,
            )
            .with_symbol(symbol);
            let target = |i: usize| {
                if let Some(s) = sessions.get(i) {
                    mouse::Target::Session(s.key.clone())
                } else if let Some(t) = terminals.get(i - sessions.len()) {
                    mouse::Target::TerminalRow(t.id)
                } else {
                    mouse::Target::CreateSession(browser.folder.clone())
                }
            };
            if !hits.manual_list(frame, viewport, &items, state.selected(), highlight, |i| {
                Some(target(i))
            }) {
                frame.render_stateful_widget(
                    List::new(items)
                        .highlight_style(highlight)
                        .highlight_symbol(symbol),
                    inner,
                    &mut state,
                );
                view.session_offset.set(state.offset());
                for (line, i) in (state.offset()..count + create_rows)
                    .take(visible_rows / 3)
                    .enumerate()
                {
                    hits.add(
                        Rect::new(inner.x, inner.y + (line * 3) as u16, inner.width, 3),
                        target(i),
                    );
                }
                let marker = if state.selected().is_some() { 2 } else { 0 };
                for (i, session) in sessions
                    .iter()
                    .skip(state.offset())
                    .take(visible_rows / 3)
                    .enumerate()
                {
                    let (title, status) = title_line(session, families[state.offset() + i]);
                    if view.activity_animation.supports(status) {
                        view.activity_animation.mark(
                            &title,
                            Rect::new(
                                inner.x + marker,
                                inner.y + (i * 3) as u16,
                                inner.width.saturating_sub(marker),
                                1,
                            ),
                            0,
                            (state.offset() + i) * 3,
                        );
                    }
                }
                hits.bar(
                    frame,
                    viewport,
                    total_rows,
                    visible_rows,
                    state.offset() * 3,
                );
            }
            if preview.is_none() {
                let top = hits
                    .offsets
                    .get(mouse::Surface::Sessions)
                    .map_or(state.offset() * 3, |top| {
                        top.min(total_rows.saturating_sub(visible_rows))
                    });
                let marker = if state.selected().is_some() { 2 } else { 0 };
                for (i, (session, family)) in sessions.iter().zip(families).enumerate() {
                    let x = marker + family.indent();
                    if family.group.count > 0
                        && x < usize::from(inner.width)
                        && let Some(y) = (i * 3).checked_sub(top).filter(|&y| y < visible_rows)
                    {
                        hits.add(
                            Rect::new(inner.x + x as u16, inner.y + y as u16, 1, 1),
                            mouse::Target::Subagents(Box::new(mouse::Target::Session(
                                session.key.clone(),
                            ))),
                        );
                    }
                }
            }
        }
        _ => {}
    }
}

const CREATE_SESSION_BUTTON: &str = "[ Create new session ]";
const CREATE_SESSION_LIST_LABEL: &str = "[ Create new session · n ]";

fn draw_empty_sessions(
    frame: &mut Frame,
    body: Rect,
    browser: &Browser,
    focused: bool,
    hits: &mut mouse::HitMap,
) {
    let margin = body.width.saturating_sub(9).min(4) / 2;
    let inner = Rect {
        x: body.x + margin,
        width: body.width - margin * 2,
        ..body
    };
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let status = if browser.loading() {
        "Loading sessions…"
    } else if browser.diagnostics().iter().any(|source| !source.complete) {
        "Session inventory incomplete.\nSee source errors below."
    } else {
        "No sessions currently shown"
    };
    let primary_style = Style::default()
        .add_modifier(Modifier::BOLD)
        .fg(if focused { Color::Cyan } else { Color::Reset });
    let muted = Style::default().fg(Color::DarkGray);
    let width = inner.width.min(40);
    let create = can_create(browser);
    let enter_creates = empty_enter_creates(browser);
    let mut gaps = true;
    let mut hints = true;
    let mut compact = false;
    let paragraph = loop {
        let mut lines: Vec<Line<'_>> = status.lines().map(Line::from).collect();
        if create {
            if gaps {
                lines.push(Line::default());
            }
            if compact {
                let label = if enter_creates {
                    "[ n / Enter New ]"
                } else {
                    "[ n New session ]"
                };
                lines.push(Line::styled(label, primary_style));
            } else {
                let shortcut = if enter_creates {
                    "Press Enter or n"
                } else {
                    "Press n"
                };
                lines.push(Line::styled(CREATE_SESSION_BUTTON, primary_style));
                lines.push(Line::styled(shortcut, primary_style));
            }
        }
        if hints {
            if gaps {
                lines.push(Line::default());
            }
            if !browser.include_archived {
                lines.push(Line::styled("a  Show archived sessions", muted));
            }
            lines.push(Line::styled("/  Search sessions", muted));
        }
        let paragraph = Paragraph::new(lines)
            .alignment(ratatui::layout::Alignment::Center)
            .wrap(Wrap { trim: true });
        if paragraph.line_count(width) <= usize::from(inner.height) {
            break paragraph;
        }
        if gaps {
            gaps = false;
        } else if hints {
            hints = false;
        } else if create && !compact {
            compact = true;
        } else {
            break paragraph;
        }
    };
    let height = paragraph.line_count(width).min(usize::from(inner.height)) as u16;
    let spare_rows = inner.height - height;
    // The pane already supplies one blank row; add three more when space permits.
    let top_offset = spare_rows.min(3);
    let content = Rect::new(
        inner.x + (inner.width - width) / 2,
        inner.y + top_offset,
        width,
        height,
    );
    if create {
        let wrapped = |text: &str| {
            Paragraph::new(text)
                .wrap(Wrap { trim: true })
                .line_count(width) as u16
        };
        let offset = wrapped(status) + u16::from(gaps);
        let label = match (compact, enter_creates) {
            (false, _) => CREATE_SESSION_BUTTON,
            (true, true) => "[ n / Enter New ]",
            (true, false) => "[ n New session ]",
        };
        let rows = wrapped(label).min(height.saturating_sub(offset));
        if rows > 0 {
            let label_width = width.min(label.len() as u16);
            hits.add(
                Rect::new(
                    content.x + (width - label_width) / 2,
                    content.y + offset,
                    label_width,
                    rows,
                ),
                mouse::Target::CreateSession(browser.folder.clone()),
            );
        }
    }
    frame.render_widget(paragraph, content);
}

fn selected_checkout(browser: &Browser) -> Option<&std::path::Path> {
    let FolderFilter::Path(path) = &browser.folder else {
        return None;
    };
    browser
        .repositories
        .values()
        .flat_map(|r| &r.worktrees)
        .find(|w| !w.bare && &w.path == path)
        .map(|w| w.path.as_path())
}

fn worktree_status_description(browser: &Browser, path: &std::path::Path) -> String {
    match browser
        .worktree_status
        .iter()
        .filter(|(root, _)| path.starts_with(root))
        .max_by_key(|(root, _)| root.components().count())
        .map(|(_, s)| s)
    {
        Some(Ok(counts)) => counts.description(),
        Some(Err(error)) => format!("Unavailable: {error}"),
        None => "Not yet available".into(),
    }
}

fn session_information(
    browser: &Browser,
    s: &crate::domain::SessionSummary,
) -> crate::info_content::Information {
    use crate::domain::{FolderStatus, RuntimeStatus};
    use crate::info_content::{Information, Row, Section, local_date};
    let value = |value: Option<&str>| {
        value
            .filter(|s| !s.is_empty())
            .unwrap_or("Not recorded")
            .to_owned()
    };
    let owner = browser
        .specs
        .iter()
        .find_map(|spec| match spec {
            crate::browser::SourceSpec::Codex { source, .. } if source.id == s.key.source_id => {
                Some(source.home.display().to_string())
            }
            _ => None,
        })
        .unwrap_or_else(|| "Not recorded".into());
    let path = s
        .cwd
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "Not recorded".into());
    let folder_state = match s.cwd.as_ref().and_then(|p| browser.folders.get(p)) {
        Some(FolderStatus::Available) => "Available".into(),
        Some(FolderStatus::Unlinked) => "Missing".into(),
        Some(FolderStatus::Inaccessible { reason }) => format!("Inaccessible: {reason}"),
        _ => "Unknown".into(),
    };
    let mut notices = vec![];
    let mut location = vec![Row::new("Folder", path.clone())];
    match browser.details.get(&s.key) {
        Some(Ok(Some(detail))) if detail.cwd != s.cwd => {
            notices.push("Folder differs from Codex's current resume destination.".into());
            location = vec![
                Row::new("Listed folder", path),
                Row::new(
                    "Resume folder",
                    detail
                        .cwd
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "Not recorded".into()),
                ),
            ];
        }
        Some(Err(error)) => notices.push(format!("Could not load session information: {error}")),
        Some(Ok(None)) => notices.push("Session no longer available".into()),
        None if browser.saved_session(&s.key).is_some() => {
            notices.push("Fetching metadata…".into());
        }
        _ => (),
    }
    if is_unlinked(browser, s) || crate::domain::resume_blocker(s).is_some() {
        notices.push(resume_hint(browser, s));
    }
    let runtime = browser.runtime_status(&s.key);
    let display = browser.display_status(&s.key, runtime);
    let mut status = Row::new(
        "Status",
        if runtime == RuntimeStatus::Unknown && !display.reviewing {
            "Unknown"
        } else {
            display.label().unwrap_or("Unknown")
        },
    );
    status.color = Some(aggregate_color(display).unwrap_or_else(|| session_status_color(runtime)));
    status.activity = Some(display);
    status.note = Some(
        match runtime {
            RuntimeStatus::Idle => "Cached by Codex; release is attempted when moving.",
            RuntimeStatus::Unloaded => "Released at the last check; moving still checks ownership.",
            RuntimeStatus::Running => "Working in Codex; close the session before moving.",
            RuntimeStatus::Waiting { .. } => "Waiting in Codex; close the session before moving.",
            RuntimeStatus::Unknown => "Live state unavailable; moving checks native ownership.",
            RuntimeStatus::Error => "Codex reported an error; moving checks native ownership.",
        }
        .into(),
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let activity = if s.updated_at == 0 {
        "Not recorded".into()
    } else {
        format!(
            "{}\n{}",
            relative_time(s.updated_at, now),
            local_date(s.updated_at)
        )
    };
    if let Some(path) = s.cwd.as_ref() {
        location.push(Row::new(
            "Uncommitted changes",
            worktree_status_description(browser, path),
        ));
    }
    location.extend([
        Row::new("Folder state", folder_state),
        Row::new(
            "Git branch",
            value(s.git.as_ref().and_then(|g| g.branch.as_deref())),
        ),
        Row::new(
            "Repository",
            value(s.git.as_ref().and_then(|g| g.origin_url.as_deref())),
        ),
    ]);
    Information {
        title: s.title.clone(),
        notices,
        sections: vec![
            Section {
                title: "Session",
                rows: vec![
                    status,
                    Row::new("Last activity", activity),
                    Row::new(
                        "Created",
                        if s.created_at == 0 {
                            "Not recorded".into()
                        } else {
                            local_date(s.created_at)
                        },
                    ),
                    Row::new(
                        "Agent",
                        if s.key.provider.0 == "codex" {
                            "Codex".into()
                        } else {
                            s.key.provider.0.clone()
                        },
                    ),
                    Row::new("Archived", if s.archived { "Yes" } else { "No" }),
                ],
            },
            Section {
                title: "Location",
                rows: location,
            },
            Section {
                title: "Technical details",
                rows: vec![
                    Row::new("Session ID", s.key.native_id.clone()),
                    Row::new("Codex home", owner),
                    Row::new(
                        "Session source",
                        if s.source_kind.as_deref() == Some("cli") {
                            "CLI".into()
                        } else {
                            value(s.source_kind.as_deref())
                        },
                    ),
                    Row::new(
                        "Git commit",
                        value(s.git.as_ref().and_then(|g| g.commit.as_deref())),
                    ),
                ],
            },
        ],
    }
}

pub struct InfoModal {
    pub session: crate::domain::SessionSummary,
    pub dialog: crate::error_dialog::ErrorDialog,
    warning: Option<String>,
    stop_notes: Vec<String>,
}
impl InfoModal {
    pub fn new(browser: &Browser, session: crate::domain::SessionSummary) -> Self {
        let mut dialog = crate::error_dialog::ErrorDialog::information("Session information", "");
        dialog.set_information(session_information(browser, &session));
        Self {
            session,
            dialog,
            warning: None,
            stop_notes: Vec::new(),
        }
    }
    fn for_view(browser: &Browser, view: &View, session: crate::domain::SessionSummary) -> Self {
        let mut info = Self::new(browser, session);
        let key = &info.session.key;
        let handles = view.terminals.borrow().session_terminals(key);
        if handles.iter().any(|handle| handle.owned)
            && browser.specs.iter().any(|spec| {
                let crate::browser::SourceSpec::Codex { source, .. } = spec else {
                    return false;
                };
                source.id == key.source_id
                    && crate::providers::codex_standalone::exact_writer(
                        &source.home,
                        &key.native_id,
                    )
                    .is_ok_and(|writer| {
                        writer.is_none_or(|writer| {
                            handles
                                .iter()
                                .any(|h| h.owned && h.group_pid == Some(writer.group))
                        })
                    })
            })
        {
            info.stop_notes.push("Managed terminal attached".into());
        }
        info.refresh_with_stop(browser, &view.stop_rows);
        info
    }
    pub fn refresh(&mut self, browser: &Browser) {
        self.refresh_with_stop(browser, &Default::default());
    }
    fn refresh_with_stop(&mut self, browser: &Browser, rows: &stop_rows::StopRows) {
        let current = session_details(browser, &self.session.key);
        let missing = current.is_none() && !browser.loading();
        if let Some(current) = current {
            self.session = current;
        }
        let mut body = session_information(browser, &self.session);
        if missing {
            body.notices.insert(
                0,
                "Session no longer available in the current inventory.".into(),
            );
        }
        if let Some(feedback) = rows.get(&self.session.key) {
            if let Some(reason) = feedback.failure() {
                body.notices.push(reason.to_owned());
                body.notices.push("d dismisses this result. Close Info and press Delete to retry with a fresh review.".into());
            } else if feedback.in_progress() {
                body.notices
                    .push("s cancels the current Stop for all remaining sessions.".into());
            }
        }
        body.notices.extend(self.stop_notes.iter().cloned());
        if let Some(warning) = &self.warning {
            body.notices.insert(0, warning.clone());
        }
        self.dialog.set_information(body);
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Action {
    CopyErrorReport,
    ConfirmStartupProject,
    DismissStartupProject,
    CopyInformation,
    CloseInformation,
    Continue,
    OpenRelink,
    OpenRecoveryRelink,
    OpenFork,
    OpenFolderMove,
    OpenDiscard,
    ArchiveSession,
    OpenSessionDelete,
    OpenSessionRelease,
    OpenFolderSessionsRelease,
    ApplySessionRelease,
    ReviewReleaseFollowUp,
    BackToReleaseResults,
    ConfirmReleaseFollowUp,
    CloseSessionRelease,
    RecoverDiscard,
    ApplyDiscard,
    RetryDiscard,
    ReleaseDiscardIdle,
    ReviewArchiveRelease,
    CopyDiscardReport,
    ReviewDiscardTerminals,
    ConfirmDiscardTerminals,
    CloseDiscard,
    PreviewFolderMove,
    ApplyFolderMove,
    CloseFolderMove,
    CancelRelink,
    RefreshTerminals,
    StopTerminals,
    PreviewRelink,
    ApplyRelink,
    RecoverRelink,
    Quit,
    Refresh,
    ResumeSelected,
    CancelResume,
    CreateNew(usize),
    ChooseSessionWorktree,
    RetryWorktreeSession,
    ReadProjectTranscript,
    ChooseTranscriptWorktree,
    CreateProject,
    NewProjectSession,
    OpenProjectTranscripts,
}

fn selected_session(browser: &Browser) -> Option<crate::domain::SessionSummary> {
    browser
        .visible_rows()
        .iter()
        .find(|s| Some(&s.key) == browser.selected.as_ref())
        .cloned()
}

fn selected_saved_row(browser: &Browser, view: &View) -> Option<crate::domain::SessionSummary> {
    if view.drawer_open && view.context() == 1 && view.editing {
        let rows = search_rows(browser, view);
        let terminals = workspace_terminals(browser, view, &rows);
        let index = search_index(view, &rows, &terminals)?;
        return rows.get(index).cloned();
    }
    selected_session(browser)
}

fn selected_subagent_group(
    browser: &Browser,
    view: &View,
) -> Option<(crate::domain::SessionKey, crate::subagents::Group)> {
    let (key, group) = match view.context() {
        0 => {
            let folders = view.folder_rows(browser);
            let FolderPaneRow::Conversation { key, family, .. } =
                folders.get(view.folder_child_index(browser, &folders)?)?
            else {
                return None;
            };
            (key.clone(), *family)
        }
        1 if view.selected_session_terminal.is_none() => {
            let key = browser.selected.as_ref()?;
            let rows = view.session_rows(browser);
            let index = rows
                .visible
                .iter()
                .position(|session| &session.key == key)?;
            (key.clone(), rows.families[index].group)
        }
        2 if !view.git_details_focused => {
            let row = selected_git_session(browser, view)?;
            (row.session.key, row.family.group)
        }
        _ => return None,
    };
    (group.count > 0).then_some((key, group))
}

fn reconcile_subagent_selection(browser: &mut Browser, view: &mut View, folders: &[FolderPaneRow]) {
    if let Some(FolderChild::Conversation(key)) = &view.folder_navigation.selected_child
        && view.folder_child_index(browser, folders).is_none()
    {
        view.folder_navigation.selected_child = browser.conversation_ancestors(key)
            .into_iter().find(|parent| folders.iter().any(|row|
                matches!(row, FolderPaneRow::Conversation { key, group, .. } if key == parent && *group == browser.folder)))
            .map(FolderChild::Conversation);
    }
    if !view.preparing
        && view.terminals.borrow().active.is_none()
        && let Some(key) = browser.selected.as_ref()
        && browser
            .saved_session(key)
            .is_some_and(|session| session.display_parent_key().is_some())
    {
        let rows = view.session_rows(browser);
        let sessions = &rows.visible;
        if !sessions.iter().any(|session| &session.key == key) {
            if let Some(parent) = browser
                .conversation_ancestors(key)
                .into_iter()
                .find(|parent| sessions.iter().any(|session| &session.key == parent))
            {
                browser.selected = Some(parent);
            }
        }
    }
}

fn codex_session_target(
    browser: &Browser,
    view: &View,
) -> Result<crate::worktree_discard::SessionTarget, String> {
    let session = selected_saved_row(browser, view).ok_or("Select a session first.")?;
    codex_target(browser, session).ok_or_else(|| "Fixture data is browse-only.".into())
}

fn codex_target(
    browser: &Browser,
    session: crate::domain::SessionSummary,
) -> Option<crate::worktree_discard::SessionTarget> {
    let source = browser.specs.iter().find_map(|spec| match spec {
        crate::browser::SourceSpec::Codex { binary, source }
            if session.key.provider.0 == "codex" && session.key.source_id == source.id =>
        {
            Some(crate::folder_move::Source {
                id: source.id.clone(),
                home: source.home.clone(),
                binary: binary.clone(),
            })
        }
        _ => None,
    })?;
    Some(crate::worktree_discard::SessionTarget { source, session })
}

fn coordination_state_dir(browser: &Browser) -> Option<&Path> {
    browser.state_path.as_deref().and_then(Path::parent)
}

fn stop_target(
    browser: &Browser,
    session: crate::domain::SessionSummary,
) -> Result<(&Path, crate::worktree_discard::SessionTarget), String> {
    let state = coordination_state_dir(browser)
        .ok_or("Persistent state is required to coordinate stopping a session.")?;
    let target =
        codex_target(browser, session).ok_or("Stopping requires a configured Codex session.")?;
    Ok((state, target))
}

fn panel_session_key(
    browser: &Browser,
    view: &View,
) -> Result<Option<crate::domain::SessionKey>, String> {
    Ok(match view.context() {
        0 if matches!(
            view.folder_child(browser),
            Some(FolderChild::OpenTerminals(_))
        ) =>
        {
            return Err("Select a session first.".into());
        }
        0 => view
            .folder_child(browser)
            .and_then(FolderChild::key)
            .cloned(),
        1 if view.drawer_open && view.editing => selected_saved_row(browser, view).map(|s| s.key),
        1 => {
            let id = view
                .terminals
                .borrow()
                .active
                .or_else(|| view.selected_session_terminal(browser));
            if let Some(id) = id {
                let terminals = view.terminals.borrow();
                Some(
                    terminals
                        .open_terminals()
                        .find(|terminal| terminal.id == id)
                        .and_then(|terminal| terminals.conversation_key(terminal))
                        .ok_or("Waiting for Codex to identify this session.")?
                        .clone(),
                )
            } else {
                browser.selected.clone()
            }
        }
        2 if !view.git_details_focused && !view.git_hidden && !view.git_size_limited => {
            selected_git_session(browser, view).map(|row| row.session.key)
        }
        _ => None,
    })
}

fn session_details(
    browser: &Browser,
    key: &crate::domain::SessionKey,
) -> Option<crate::domain::SessionSummary> {
    browser
        .open_sessions()
        .into_iter()
        .find_map(|(session, _)| (&session.key == key).then_some(session))
        .or_else(|| browser.saved_session(key))
}

fn selected_session_details(
    browser: &Browser,
    view: &View,
) -> Result<crate::domain::SessionSummary, String> {
    panel_session_key(browser, view)?
        .and_then(|key| session_details(browser, &key))
        .ok_or_else(|| "Select a session first.".into())
}

fn selected_or_retained_session(
    browser: &Browser,
    view: &View,
) -> Result<crate::domain::SessionSummary, String> {
    let key = panel_session_key(browser, view)?.ok_or("Select a session first.")?;
    session_details(browser, &key)
        .or_else(|| view.stop_rows.get(&key).map(|row| row.session.clone()))
        .ok_or_else(|| "Select a session first.".into())
}

fn release_targets(
    browser: &Browser,
    view: &View,
) -> Result<Vec<crate::worktree_discard::SessionTarget>, String> {
    if coordination_state_dir(browser).is_none() {
        return Err("Persistent state is required to coordinate stopping sessions.".into());
    }
    if let Some(picker) = &view.open_sessions {
        let rows = activity::rows(browser, &view.stop_rows);
        let row = picker
            .target(&rows)
            .ok_or("Select an open session first.")?;
        return Ok(vec![stop_target(browser, row.session.clone())?.1]);
    }
    // An unloaded parent can still have live descendants. Retained feedback
    // supplies identity only. The worker always reviews current ownership.
    let session = selected_or_retained_session(browser, view)?;
    let (_, target) = stop_target(browser, session)?;
    Ok(vec![target])
}

fn folder_release_targets(
    browser: &Browser,
    view: &View,
) -> Result<Vec<crate::worktree_discard::SessionTarget>, String> {
    if coordination_state_dir(browser).is_none() {
        return Err("Persistent state is required to coordinate stopping sessions.".into());
    }
    let root = workspace_folder(browser, view).ok_or("Select a concrete folder first.")?;
    let targets: Vec<_> = browser
        .open_sessions()
        .into_iter()
        .filter(|(session, _)| {
            session.cwd.as_ref().is_some_and(|cwd| {
                browser.path_in_subtree(cwd, &root)
                    && view
                        .workspace
                        .active
                        .as_ref()
                        .is_none_or(|workspace| browser.workspace_contains_path(workspace, cwd))
            })
        })
        .filter_map(|(session, _)| codex_target(browser, session))
        .collect();
    if targets.is_empty() {
        Err("This folder has no open Codex sessions.".into())
    } else {
        Ok(targets)
    }
}

fn session_delete_target(
    browser: &Browser,
    view: &View,
) -> Result<crate::worktree_discard::SessionTarget, String> {
    let target = codex_session_target(browser, view)?;
    if browser.state_path.is_none() {
        return Err("Persistent state is required to coordinate session deletion.".into());
    }
    Ok(target)
}

fn session_archive_target(
    browser: &Browser,
    view: &View,
) -> Result<crate::worktree_discard::SessionTarget, String> {
    let target = codex_session_target(browser, view)?;
    if target.session.archived {
        return Err("This session is already archived.".into());
    }
    if browser.state_path.is_none() {
        return Err("Persistent state is required to coordinate session archiving.".into());
    }
    Ok(target)
}

fn relink_unavailable(browser: &Browser) -> Option<String> {
    selected_session(browser)
        .ok_or_else(|| "Select a session first.".into())
        .and_then(|session| relink_blocker(browser, &session).map_or(Ok(()), Err))
        .err()
}

fn relink_session(browser: &Browser, view: &View) -> Result<crate::domain::SessionSummary, String> {
    let session = if view.context() == 1 && view.drawer_open && view.editing {
        let rows = search_rows(browser, view);
        let terminals = workspace_terminals(browser, view, &rows);
        let index = search_index(view, &rows, &terminals).ok_or("Select a session first.")?;
        if let Some(row) = rows.get(index) {
            row.clone()
        } else {
            terminals
                .get(index - rows.len())
                .and_then(|terminal| terminal.key.as_ref())
                .and_then(|key| session_details(browser, key))
                .ok_or("Waiting for Codex to identify this session.")?
        }
    } else if view.context() == 1 && view.selected_session_terminal(browser).is_none() {
        selected_saved_row(browser, view).ok_or("Select a session first.")?
    } else {
        selected_session_details(browser, view)?
    };
    if let Some(reason) = relink_blocker(browser, &session) {
        return Err(reason);
    }
    Ok(session)
}

fn fork_session(browser: &Browser, view: &View) -> Result<crate::domain::SessionSummary, String> {
    let session = selected_session_details(browser, view)?;
    if codex_target(browser, session.clone()).is_none() {
        return Err("Select a saved Codex session.".into());
    }
    if !session.cwd.as_deref().is_some_and(Path::is_dir) {
        return Err("The session needs an accessible Git checkout.".into());
    }
    Ok(session)
}

fn relink_blocker(browser: &Browser, session: &crate::domain::SessionSummary) -> Option<String> {
    if browser.loading() {
        return Some("Wait for discovery to finish.".into());
    }
    let index=browser.specs.iter().position(|s|matches!(s,crate::browser::SourceSpec::Codex{source,..} if source.id==session.key.source_id));
    let Some(index) = index else {
        return Some("Fixture data is browse-only.".into());
    };
    if browser.sources[index].error.is_some() || !browser.sources[index].warnings.is_empty() {
        return Some("Resolve source discovery warnings before relinking.".into());
    }
    if !matches!(
        crate::domain::classify_folder(session.cwd.as_deref()),
        crate::domain::FolderStatus::Available | crate::domain::FolderStatus::Unlinked
    ) {
        return Some("Relinking requires a known original folder that is not inaccessible.".into());
    }
    if browser.state_path.is_none() {
        return Some("Persistent state is required for relocation recovery.".into());
    }
    None
}
enum FolderMoveResult {
    Preview(Result<crate::folder_move::Plan, String>),
    Applied(crate::folder_move::Outcome),
}
enum RelinkResult {
    Standalone(crate::providers::codex_standalone::move_client::Review),
    ChooseDestination,
    DestinationError(String),
    Forked(Result<crate::domain::SessionSummary, String>),
    Terminals(Result<Vec<crate::providers::codex_terminals::Terminal>, crate::relocation::Failure>),
    Preview(Result<crate::family_relink::Plan, crate::relocation::Failure>),
    FamilyApplied(Result<crate::move_processes::Report, String>),
    Applied(crate::relocation::Outcome),
}
fn creation_sources(browser: &Browser) -> Vec<usize> {
    browser
        .specs
        .iter()
        .enumerate()
        .filter_map(|(i, spec)| spec.creation_source_id().map(|_| i))
        .collect()
}
fn open_conversation(
    browser: &mut Browser,
    view: &mut View,
    key: crate::domain::SessionKey,
) -> Action {
    let hosted = view.terminals.borrow().hosted_session_id(&key);
    if let Some(id) = hosted {
        // Do not mutate the browser before an existing session's route is known.
        return session_navigation::open_conversation_terminal(browser, view, id, key);
    }
    if promote_session_preview(view, &key) {
        let active = view.terminals.borrow().active;
        if active.is_some() && view.message.is_none() {
            session_navigation::open_local(browser, view);
            browser.selected = Some(key);
        }
        return Action::Continue;
    }
    let Some(session) = browser.saved_session(&key) else {
        view.editing = false;
        view.open_sessions = None;
        view.folder_navigation.selected_child = None;
        if view.git_focus
            && let Some(annotation) =
                selected_git_session(browser, view).filter(|row| row.session.key == key)
        {
            browser.open_folder(annotation.root);
            view.drawer_git = false;
            view.git_focus = false;
            view.focus = 0;
        }
        view.message = Some("Codex has not made this session available to open yet.".into());
        return Action::Continue;
    };
    if crate::domain::classify_folder(session.cwd.as_deref())
        == crate::domain::FolderStatus::Unlinked
    {
        view.editing = false;
        view.open_sessions = None;
        view.worktree_picker = None;
        view.folder_navigation.selected_child = None;
        view.folder_navigation.return_from_sessions = None;
        view.relink_selection = Some(key);
        Action::OpenRelink
    } else {
        view.resume_selection = Some(key);
        Action::ResumeSelected
    }
}

fn preview_shortcut(browser: &Browser, view: &mut View, edit: bool) -> Action {
    view.transferred_workspace.preview_covered = false;
    if view.checkout_preview.has_dialog()
        || !matches!(view.workflow_modal(), None | Some(Modal::OpenSessions(_)))
    {
        return Action::Continue;
    }
    let target = view
        .checkout_preview_owner(browser)
        .map(|owner| (owner.folder, owner.key))
        .or_else(|| {
            let key = view
                .open_sessions
                .as_ref()
                .and_then(|picker| picker.focused_key().cloned())
                .or_else(|| browser.selected.clone())?;
            Some((browser.session_folder(&key)?.to_owned(), Some(key)))
        })
        .or_else(|| match &browser.folder {
            FolderFilter::Path(folder) => Some((folder.clone(), None)),
            _ => None,
        });
    if let Some((folder, key)) = target {
        view.checkout_preview.press_checkout(
            browser,
            crate::checkout_preview::Owner { folder, key },
            None,
            edit,
        );
    } else if !view.checkout_preview.show_running_checkout() {
        view.message = Some("Select a checkout to launch its preview.".into());
    }
    Action::Continue
}

fn focus_sessions_at_folder(browser: &mut Browser, view: &mut View, folder: &Path) {
    if !matches!(&browser.folder, FolderFilter::Path(path) if path == folder) {
        open_session_folder(browser, folder);
    }
    view.show_workspace_tab(1);
    view.search_selected = None;
    browser.query.clear();
    browser.reconcile(0);
    view.selected_session_terminal = None;
    view.session_create_folder = None;
}

fn focus_child_in_sessions(browser: &mut Browser, view: &mut View, child: FolderChild) {
    let FolderFilter::Path(parent) = browser.folder.clone() else {
        return;
    };
    let key = match child {
        FolderChild::OpenTerminals(folder) => {
            let id = view
                .terminals
                .borrow()
                .unidentified_codex_terminals(browser)
                .find(|t| t.folder == folder)
                .map(|t| t.id);
            if let Some(id) = id {
                focus_sessions_at_folder(browser, view, &folder);
                view.folder_navigation.return_from_sessions = Some((folder, parent));
                view.selected_session_terminal = Some(id);
            }
            return;
        }
        FolderChild::Conversation(key) => key,
    };
    let session = browser
        .open_sessions()
        .into_iter()
        .find(|(session, _)| session.key == key)
        .map(|(session, _)| session);
    let folder = session
        .and_then(|session| session.cwd)
        .unwrap_or_else(|| parent.clone());
    if parent != folder {
        browser.open_folder(folder.clone());
    }
    focus_sessions_at_folder(browser, view, &folder);
    view.folder_navigation.return_from_sessions = Some((folder, parent));
    browser.selected = Some(key);
}

fn enter_folder(browser: &mut Browser, view: &mut View) -> Action {
    let FolderFilter::Path(folder) = browser.folder.clone() else {
        return Action::Continue;
    };
    enter_folder_at(browser, view, &folder)
}

fn enter_folder_at(browser: &mut Browser, view: &mut View, folder: &Path) -> Action {
    if !matches!(&browser.folder, FolderFilter::Path(path) if path == folder) {
        open_session_folder(browser, folder);
    }
    let mut choices: BTreeSet<_> = browser
        .catalog()
        .iter()
        .filter(|session| {
            !session.archived
                && session.cwd.as_deref().is_some_and(|path| {
                    browser.folder_matches_path(folder, path)
                        && browser
                            .focus_root
                            .as_ref()
                            .is_none_or(|root| browser.path_in_subtree(path, root))
                })
        })
        .map(|session| session.key.clone())
        .collect();
    choices.extend(
        browser
            .open_sessions()
            .into_iter()
            .filter_map(|(session, _)| {
                session
                    .cwd
                    .as_ref()
                    .is_some_and(|path| browser.folder_matches_path(folder, path))
                    .then_some(session.key)
            }),
    );
    let unresolved: Vec<_> = {
        let terminals = view.terminals.borrow();
        terminals
            .open_terminals()
            .filter(|terminal| {
                browser.folder_matches_path(folder, &terminal.folder)
                    && terminals.conversation_key(terminal).is_none()
            })
            .map(|terminal| terminal.id)
            .collect()
    };
    if choices.is_empty()
        && let [id] = unresolved.as_slice()
    {
        session_navigation::open(browser, view, *id);
        return Action::Continue;
    }
    if browser.loading() || browser.diagnostics().iter().any(|source| !source.complete) {
        browse_folder_sessions(browser, view, folder);
        return Action::Continue;
    }
    if unresolved.is_empty() {
        match choices.len() {
            0 if !creation_sources(browser).is_empty() => {
                return choose_new_session(browser, view, folder.to_path_buf(), true);
            }
            1 => {
                if let Some(key) = choices.into_iter().next() {
                    return open_conversation(browser, view, key);
                }
            }
            _ => {}
        }
    }
    browse_folder_sessions(browser, view, folder);
    Action::Continue
}

fn browse_folder_sessions(browser: &mut Browser, view: &mut View, folder: &Path) {
    if !matches!(&browser.folder, FolderFilter::Path(path) if path == folder) {
        open_session_folder(browser, folder);
    }
    view.folders_hidden = false;
    focus_sessions_at_folder(browser, view, folder);
}

// A linked worktree can be displayed below a main checkout with a different parent.
fn open_session_folder(browser: &mut Browser, folder: &Path) {
    if let Some(main) = browser.repositories.values().find_map(|repository| {
        repository
            .worktrees
            .iter()
            .any(|worktree| worktree.path == folder)
            .then(|| repository.worktrees.first())
            .flatten()
    }) {
        browser
            .expanded
            .extend(main.path.ancestors().map(PathBuf::from));
    }
    browser.open_folder(folder.to_path_buf());
}

fn open_terminal(view: &mut View, id: u64) {
    let result = {
        let mut terminals = view.terminals.borrow_mut();
        let closing = terminals
            .open_terminals()
            .any(|terminal| terminal.id == id && terminal.is_closing());
        if closing {
            Err("The session is stopping. Wait for it to stop before reopening it.")
        } else if terminals.activate(id) {
            Ok(())
        } else {
            Err("The session could not be opened. Try again after the list refreshes.")
        }
    };
    if let Err(message) = result {
        view.message = Some(message.into());
        return;
    }
    show_terminal(view);
}

fn show_terminal(view: &mut View) {
    if view.drawer_open {
        view.toggle_drawer();
        if view.drawer_open {
            return;
        }
    }
    view.focus = 1;
    view.git_focus = false;
    view.session_create_folder = None;
    view.message = None;
}

fn show_session_terminal(browser: &mut Browser, view: &mut View) {
    show_terminal(view);
    view.selected_session_terminal = None;
    browser.query.clear();
    let folder = view.terminals.borrow().active_folder();
    if let Some(folder) = folder
        && !matches!(&browser.folder, FolderFilter::Path(path) if path == &folder)
    {
        open_session_folder(browser, &folder);
    }
}

fn create_session(browser: &mut Browser, view: &mut View) -> Action {
    if let Some(reason) = unavailable(Command::Create, browser, view) {
        view.message = Some(reason);
        return Action::Continue;
    }
    if view.workspace_search_visible() && view.can_open_git() {
        return Action::ChooseSessionWorktree;
    }
    if view.drawer_open {
        let folder = if view.context() == 1 {
            workspace_folder(browser, view)
        } else if let FolderFilter::Path(path) = &browser.folder {
            Some(path.clone())
        } else {
            None
        };
        if let Some(folder) = folder {
            view.creation_folder = Some(folder);
            view.new_session_dialog = true;
            view.automatic_creation = false;
            view.source_picker = Some(0);
            view.source_control = if creation_sources(browser).len() == 1 {
                2
            } else {
                0
            };
            view.source_offset.set(0);
            view.source_page_size.set(0);
            view.message = None;
            view.transcript_dialogs.continuation = None;
        }
        return Action::Continue;
    }
    show_terminal(view);
    let FolderFilter::Path(folder) = &browser.folder else {
        return Action::Continue;
    };
    choose_new_session(browser, view, folder.clone(), false)
}

fn startup_project_prompt(
    setup: crate::workspace::ProjectSetup,
    state_path: Option<&Path>,
) -> Result<Option<crate::error_dialog::ErrorDialog>, String> {
    if setup.initialized()? {
        return Ok(None);
    }
    let preference_error = match state_path {
        Some(state) => {
            match crate::state::project_prompt_dismissed(state, setup.dismissal_identity()) {
                Ok(true) => return Ok(None),
                Ok(false) => None,
                Err(error) => Some(format!("Could not read the prompt preference: {error}")),
            }
        }
        None => None,
    };
    let mut dialog = crate::error_dialog::ErrorDialog::information(
        "Create agent project?",
        startup_project_body(&setup, preference_error.as_deref()),
    );
    dialog.button_focus = 0;
    dialog.project_startup = Some(setup);
    Ok(Some(dialog))
}

fn startup_project_body(setup: &crate::workspace::ProjectSetup, warning: Option<&str>) -> String {
    let path = safe_text(&setup.root().display().to_string());
    let mut body = if setup.dismissal_identity() == setup.root() {
        format!("Create an agent project in {path}?\n\nDon’t ask again applies to this folder.")
    } else {
        format!(
            "Create an agent project in {path}? Tracr will save new conversation turns as transcript files.\n\nDon’t ask again applies to this repository and its linked worktrees."
        )
    };
    if let Some(warning) = warning {
        body.push_str("\n\n");
        body.push_str(&safe_text(warning));
    }
    body
}

fn dismiss_startup_project(browser: &Browser, view: &mut View) {
    let Some(dialog) = view.error_dialog.as_mut() else {
        return;
    };
    let Some(setup) = dialog.project_startup.as_ref() else {
        return;
    };
    let result = browser
        .state_path
        .as_deref()
        .ok_or_else(|| std::io::Error::other("Local Tracr state is unavailable"))
        .and_then(|state| crate::state::dismiss_project_prompt(state, setup.dismissal_identity()));
    match result {
        Ok(()) => view.error_dialog = None,
        Err(error) => dialog.set_body(startup_project_body(
            setup,
            Some(&format!("Could not save the prompt preference: {error}")),
        )),
    }
}

async fn apply_project_setup(
    setup: &crate::workspace::ProjectSetup,
    browser: &mut Browser,
    view: &mut View,
) -> Result<(), String> {
    setup.create().await?;
    browser.invalidate_workspace_membership();
    if let Some(workspace) = &view.workspace.active
        && let Some(updated) =
            crate::workspace::Workspace::resolve(&workspace.selected_path).await?
    {
        view.workspace.active = Some(updated);
    }
    view.message = Some("Agent project initialized.".into());
    Ok(())
}

async fn confirm_startup_project(browser: &mut Browser, view: &mut View) {
    let Some(expected) = view
        .error_dialog
        .as_mut()
        .and_then(|dialog| dialog.project_startup.take())
    else {
        return;
    };
    view.error_dialog = None;
    if let Err(error) = apply_project_setup(&expected, browser, view).await {
        view.error_dialog = Some(crate::error_dialog::ErrorDialog::new(
            "Could not create project",
            "Choose Create project from Sessions actions to try again.",
            error,
        ));
    }
}

fn create_project(checkout: &crate::project::Checkout, view: &mut View) -> Result<(), String> {
    checkout.create()?;
    view.message = Some("Agent project initialized in this checkout.".into());
    Ok(())
}

async fn handle_project_action(action: Action, browser: &mut Browser, view: &mut View) {
    if action == Action::CreateProject
        && view.context() == 1
        && let Some(target) = view
            .workspace
            .active
            .as_ref()
            .and_then(crate::workspace::Workspace::setup_target)
    {
        if let Err(error) = apply_project_setup(&target, browser, view).await {
            view.message = Some(error);
        }
        return;
    }
    let Some(crate::git_discovery::Outcome::Repository {
        repository: expected,
        root: Some(root),
    }) = selected_git_context(browser)
    else {
        view.message = Some(
            if action == Action::CreateProject {
                "Select a folder inside a Git checkout first."
            } else {
                "Select a Git checkout first."
            }
            .into(),
        );
        return;
    };
    let root = root.clone();
    let common_dir = expected.common_dir.clone();
    let result = async {
        let checkout = crate::project::Checkout::resolve(&root)
            .await?
            .filter(|checkout| checkout.root == root && checkout.common_dir == common_dir)
            .ok_or("The selected Git checkout changed. Refresh and try again.")?;
        if action == Action::CreateProject {
            create_project(&checkout, view)?;
            return Ok::<_, String>(None);
        }

        new_session_worktree_picker(browser, &checkout.common_dir, &checkout.root, true)
            .await
            .map(Some)
    }
    .await;

    match result {
        Ok(Some(picker)) => {
            view.message = None;
            view.worktree_picker = Some(picker);
        }
        Ok(None) => {}
        Err(error) => view.message = Some(error),
    }
}

async fn new_session_worktree_picker(
    browser: &mut Browser,
    common_dir: &Path,
    opened_path: &Path,
    require_project: bool,
) -> Result<WorktreePicker, String> {
    let repository = crate::git::inventory(common_dir).await?;
    let matches: Vec<_> = repository
        .worktrees
        .iter()
        .filter(|w| !w.bare && !w.prunable && w.path.is_dir())
        .cloned()
        .collect();
    if matches.is_empty() {
        return Err("No available worktrees for this project.".into());
    }
    if require_project
        && !matches.iter().any(|w| {
            crate::project::Checkout {
                root: w.path.clone(),
                common_dir: common_dir.to_owned(),
            }
            .initialized()
                == Ok(true)
        })
    {
        crate::project::Checkout {
            root: opened_path.to_owned(),
            common_dir: common_dir.to_owned(),
        }
        .initialized()?;
        return Err("Create a project in this repository first.".into());
    }
    let selected = matches
        .iter()
        .enumerate()
        .filter(|(_, w)| opened_path.starts_with(&w.path))
        .max_by_key(|(_, w)| w.path.components().count())
        .map_or(0, |(i, _)| i);
    let name = crate::project::name(&repository);
    browser.repository_errors.remove(common_dir);
    browser.install_repository(repository);
    Ok(WorktreePicker {
        offset: Default::default(),
        repository: common_dir.to_owned(),
        purpose: WorktreePurpose::ProjectSession(name),
        matches,
        selected,
        page_size: Default::default(),
    })
}

async fn open_project_transcripts(browser: &Browser, view: &mut View) {
    let Some(crate::git_discovery::Outcome::Repository {
        repository,
        root: Some(root),
    }) = selected_git_context(browser)
    else {
        view.message = Some("Select a Git checkout first.".into());
        return;
    };
    let expected = crate::project::Checkout {
        root: root.clone(),
        common_dir: repository.common_dir.clone(),
    };
    let result = async {
        if crate::project::Checkout::resolve(&expected.root)
            .await?
            .as_ref()
            != Some(&expected)
        {
            return Err("The selected checkout changed. Refresh the Git view.".into());
        }
        let repository = crate::git::inventory(&expected.common_dir).await?;
        tokio::task::spawn_blocking(move || crate::project_transcripts::catalog(&repository))
            .await
            .map_err(|error| error.to_string())
    }
    .await;
    match result {
        Ok(catalog) if catalog.rows.is_empty() => {
            view.transcript_dialogs.picker = None;
            view.message = Some(if catalog.skipped == 0 {
                "No shared transcripts were found in this project.".into()
            } else {
                format!(
                    "No readable shared transcripts. Skipped {} unreadable entries.",
                    catalog.skipped
                )
            });
        }
        Ok(catalog) => {
            let preferred = view
                .transcript_dialogs
                .picker
                .as_ref()
                .and_then(|picker| picker.rows.get(picker.selected))
                .map(|row| row.path.as_path());
            if catalog.skipped != 0 {
                view.message = Some(format!(
                    "Skipped {} unreadable project entries.",
                    catalog.skipped
                ));
            } else {
                view.message = None;
            }
            view.transcript_dialogs.picker = Some(project_transcripts::Picker::new(
                catalog,
                preferred,
                &expected.root,
            ));
        }
        Err(error) => view.message = Some(error),
    }
}

fn read_project_transcript(browser: &Browser, view: &mut View) {
    let Some(record) = view
        .transcript_dialogs
        .picker
        .as_ref()
        .and_then(|picker| picker.rows.get(picker.selected))
    else {
        return;
    };
    match record.read() {
        Ok(transcript) => {
            let mut dialog = crate::error_dialog::ErrorDialog::information(
                safe_text(&record.title),
                crate::project_transcripts::display(&transcript),
            );
            if !creation_sources(browser).is_empty() && coordination_state_dir(browser).is_some() {
                dialog.set_follow_up("Continue");
                dialog.shared_transcript = Some(record.clone());
            }
            view.error_dialog = Some(dialog);
        }
        Err(error) => {
            view.error_dialog = Some(crate::error_dialog::ErrorDialog::new(
                "Could not read the transcript",
                "Refresh the catalog and try again.",
                safe_text(&error),
            ));
        }
    }
}

async fn choose_transcript_worktree(browser: &mut Browser, view: &mut View) {
    let Some(record) = view
        .error_dialog
        .as_ref()
        .and_then(|dialog| dialog.shared_transcript.clone())
    else {
        return;
    };
    let result = async {
        let repository = crate::git::inventory(&record.checkout.common_dir).await?;
        let matches: Vec<_> = repository
            .worktrees
            .iter()
            .filter(|worktree| {
                !worktree.bare
                    && !worktree.prunable
                    && worktree.path.is_dir()
                    && crate::project::Checkout {
                        root: worktree.path.clone(),
                        common_dir: repository.common_dir.clone(),
                    }
                    .initialized()
                        == Ok(true)
            })
            .cloned()
            .collect();
        if matches.is_empty() {
            return Err("No initialized worktree is available for this project.".to_owned());
        }
        let selected = matches
            .iter()
            .position(|worktree| worktree.path == record.checkout.root)
            .unwrap_or_default();
        Ok((repository, matches, selected))
    }
    .await;
    match result {
        Ok((repository, matches, selected)) => {
            let common_dir = repository.common_dir.clone();
            browser.repository_errors.remove(&common_dir);
            browser.install_repository(repository);
            view.error_dialog = None;
            view.transcript_dialogs.picker = None;
            view.worktree_picker = Some(WorktreePicker {
                offset: Default::default(),
                repository: common_dir,
                purpose: WorktreePurpose::ContinueTranscript(Box::new(record)),
                matches,
                selected,
                page_size: Default::default(),
            });
        }
        Err(error) => {
            view.error_dialog = Some(crate::error_dialog::ErrorDialog::new(
                "Could not choose a worktree",
                "Return to the catalog to try again.",
                error,
            ));
        }
    }
}

fn accept_creation_source(view: &mut View, source: usize) -> Action {
    if let Some((path, commit)) = view.pending_worktree_target.take() {
        let mut form = crate::worktree_create_ui::Modal::new(path, commit);
        form.session_source = Some(source);
        view.worktree_create = Some(form);
        Action::Continue
    } else {
        Action::CreateNew(source)
    }
}

async fn launch_worktree_session(
    browser: &Browser,
    view: &mut View,
    path: PathBuf,
    source: usize,
    host_ready: Result<(), String>,
    capture: Option<&mut crate::capture::Capture>,
) {
    let result = async {
        host_ready?;
        let command = browser.specs[source].prepare_interactive_new(&path).await?;
        let started = crate::capture::Observation::now();
        let title = crate::inline_terminal::titles::untitled(&path);
        view.terminals
            .get_mut()
            .launch(&command, None, title)
            .map_err(|e| e.to_string())?;
        if let (Some(capture), Some(id)) = (capture, view.terminals.get_mut().active) {
            capture.mark_new(id, started, None);
        }
        Ok::<(), String>(())
    }
    .await;
    match result {
        Ok(()) => show_terminal(view),
        Err(error) => {
            let mut dialog = crate::error_dialog::ErrorDialog::new(
                "Couldn't start session",
                format!("Worktree created at {}", path.display()),
                error,
            );
            dialog.set_follow_up("Retry session");
            dialog.button_focus = 2;
            dialog.retry_worktree_session = Some((path, source));
            view.error_dialog = Some(dialog);
        }
    }
}

fn choose_new_session(
    browser: &Browser,
    view: &mut View,
    folder: PathBuf,
    automatic: bool,
) -> Action {
    let sources = creation_sources(browser);
    view.transcript_dialogs.continuation = None;
    view.creation_folder = Some(folder);
    view.automatic_creation = automatic;
    if sources.len() == 1 {
        return Action::CreateNew(sources[0]);
    }
    view.source_picker = Some(0);
    view.source_page_size.set(0);
    view.source_control = 0;
    Action::Continue
}

fn promote_session_preview(view: &mut View, key: &crate::domain::SessionKey) -> bool {
    let mut preview = view.session_preview.borrow_mut();
    if !preview.terminals.owns(key) {
        return false;
    }
    if preview.promote(&mut view.terminals.borrow_mut(), key) {
        view.message = None;
    } else {
        view.message =
            Some("The session preview is closing. Try opening the session again shortly.".into());
    }
    true
}

fn can_create(browser: &Browser) -> bool {
    !browser.loading()
        && matches!(browser.folder, FolderFilter::Path(_))
        && !creation_sources(browser).is_empty()
}

fn empty_enter_creates(browser: &Browser) -> bool {
    can_create(browser)
        && browser.query.trim().is_empty()
        && !browser.diagnostics().iter().any(|source| !source.complete)
}

fn resume_hint(browser: &Browser, session: &crate::domain::SessionSummary) -> String {
    if browser
        .specs
        .iter()
        .all(|s| matches!(s, crate::browser::SourceSpec::Fixture(_)))
    {
        return "Fixture data is browse-only.".into();
    }
    if let Some(reason) = crate::domain::resume_blocker(session) {
        return reason.into();
    }
    if let Some(Ok(Some(detail))) = browser.details.get(&session.key) {
        if let Some(reason) = crate::domain::resume_blocker(detail) {
            return reason.into();
        }
    }
    if is_unlinked(browser, session) {
        return relink_unavailable(browser)
            .unwrap_or_else(|| "Folder missing — Enter or m to move session.".into());
    }
    "Enter opens the session; the destination is checked again before launch.".into()
}

fn drawer_shortcut(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('`') && key.modifiers == KeyModifiers::ALT
}

fn open_sessions_shortcut(view: &View, key: KeyEvent) -> bool {
    bindings::sessions_toggle_key(key)
        && view.checkout_modal().is_none()
        && matches!(view.workflow_modal(), None | Some(Modal::OpenSessions(_)))
}

fn open_activity(browser: &mut Browser, view: &mut View, key: KeyEvent) -> Action {
    if key.kind == KeyEventKind::Press && view.open_sessions.is_none() {
        let mut reminder = view.drawer_reminder.get();
        reminder.learn();
        view.drawer_reminder.set(reminder);
        return execute_command(Command::OpenSessions, browser, view);
    }
    Action::Continue
}

fn stop_session_key(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && match key.modifiers {
            KeyModifiers::NONE => matches!(key.code, KeyCode::Delete | KeyCode::Char('x' | 'U')),
            KeyModifiers::SHIFT => matches!(key.code, KeyCode::Char('u' | 'U')),
            _ => false,
        }
}

pub fn handle_key(browser: &mut Browser, view: &mut View, key: KeyEvent) -> Action {
    if view.workspace_modifier_input(&Event::Key(key)) {
        return Action::Continue;
    }
    let key = workspace_keyboard::normalize_mode_key(key, None);
    if view.continuation_input(&Event::Key(key)) {
        return Action::Continue;
    }
    if let Some(editor) = &mut view.binding_editor {
        if editor.input(&mut view.bindings, Event::Key(key)) {
            view.binding_editor = None;
        }
        return Action::Continue;
    }
    if project_filter::input(browser, view, &Event::Key(key)) {
        return Action::Continue;
    }
    match view.bindings.translate(browser, view, key) {
        Some(key) => handle_mapped_key(browser, view, key),
        None => Action::Continue,
    }
}
fn handle_mapped_key(browser: &mut Browser, view: &mut View, key: KeyEvent) -> Action {
    let action = handle_workspace_key(browser, view, key);
    workspace_transfer::restore_if_closed(browser, view);
    action
}
fn handle_workspace_key(browser: &mut Browser, view: &mut View, key: KeyEvent) -> Action {
    if key.code == KeyCode::Esc
        && key.modifiers.is_empty()
        && view.checkout_modal().is_none()
        && matches!(view.workflow_modal(), None | Some(Modal::OpenSessions(_)))
        && (view.drawer_open
            || view.open_sessions.is_some()
            || view.terminals.borrow().active.is_none())
    {
        if key.kind == KeyEventKind::Press {
            view.open_sessions = None;
            if view.drawer_open && view.transferred_workspace.depth() > 0 {
                view.toggle_drawer();
            } else if view.chooser_open() {
                view.cancel_workspace_chooser(browser);
            } else if view.workspace.active.is_none() || view.terminals.borrow().active.is_none() {
                view.select_workspace_mode(browser, 0);
            } else if view.drawer_open {
                view.toggle_drawer();
            }
        }
        return Action::Continue;
    }
    if view.workspace_mode_key(browser, key) {
        return Action::Continue;
    }
    if open_sessions_shortcut(view, key) {
        return open_activity(browser, view, key);
    }
    if key.code == KeyCode::F(5)
        && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
    {
        return if key.kind == KeyEventKind::Press {
            preview_shortcut(browser, view, key.modifiers == KeyModifiers::SHIFT)
        } else {
            Action::Continue
        };
    }
    if view.error_dialog.is_some()
        || view.terminal_recovery.is_some()
        || view.session_jump_failure.is_some()
    {
        return handle_area_key(browser, view, key);
    }
    if let Some(modal) = &mut view.session_release {
        return modal.key(key);
    }
    if let Some(discard) = &mut view.discard {
        return discard.key(key);
    }
    if drawer_shortcut(key) {
        if !view.new_session_dialog && key.kind == KeyEventKind::Press {
            view.toggle_drawer();
        }
        return Action::Continue;
    }
    view.normalize_focus();
    let action = handle_area_key(browser, view, key);
    view.normalize_focus();
    action
}

fn handle_area_key(browser: &mut Browser, view: &mut View, key: KeyEvent) -> Action {
    if key.kind == KeyEventKind::Release {
        return Action::Continue;
    }
    if key.code == KeyCode::Char('b')
        && key.modifiers == KeyModifiers::CONTROL
        && !view.modal_open()
    {
        if key.kind == KeyEventKind::Press {
            return execute_command(Command::BackgroundTerminal, browser, view);
        }
        return Action::Continue;
    }
    if view.drawer_open && key.modifiers == KeyModifiers::ALT {
        let command = match key.code {
            KeyCode::Up => Some(Command::PaneUp),
            KeyCode::Down => Some(Command::PaneDown),
            KeyCode::Left => Some(Command::PaneLeft),
            KeyCode::Right => Some(Command::PaneRight),
            _ => None,
        };
        if let Some(command) = command {
            // These keys belong to pane navigation, never to a dialog's arrows.
            if view.modal_open() {
                return Action::Continue;
            }
            return execute_command(command, browser, view);
        }
    }
    if let Some(dialog) = view.terminal_recovery.as_mut() {
        use crate::terminal_recovery::Event;
        return match dialog.key(key) {
            Event::None => Action::Continue,
            Event::Cancel => {
                view.terminal_recovery = None;
                view.relink = None;
                Action::Continue
            }
            Event::Refresh => Action::RefreshTerminals,
            Event::Stop => Action::StopTerminals,
            Event::Retry => {
                view.terminal_recovery = None;
                Action::ApplyRelink
            }
        };
    }
    if let Some(dialog) = view.error_dialog.as_mut() {
        match dialog.key(key) {
            crate::error_dialog::Event::Copy => return Action::CopyErrorReport,
            crate::error_dialog::Event::DismissProjectPrompt => {
                return Action::DismissStartupProject;
            }
            crate::error_dialog::Event::Close => view.error_dialog = None,
            crate::error_dialog::Event::FollowUp if dialog.retry_worktree_session.is_some() => {
                return Action::RetryWorktreeSession;
            }
            crate::error_dialog::Event::FollowUp if dialog.project_startup.is_some() => {
                return Action::ConfirmStartupProject;
            }
            crate::error_dialog::Event::FollowUp if dialog.shared_transcript.is_some() => {
                return Action::ChooseTranscriptWorktree;
            }
            crate::error_dialog::Event::None | crate::error_dialog::Event::FollowUp => {}
        }
        return Action::Continue;
    }
    if view.preparing {
        return match key.code {
            KeyCode::Esc => Action::CancelResume,
            KeyCode::Char('q') => Action::Quit,
            _ => Action::Continue,
        };
    }
    if view.source_picker.is_none()
        && let Some(mut picker) = view.worktree_picker.take()
    {
        match key.code {
            KeyCode::Esc => return Action::Continue,
            KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End => {
                picker.selected = list_index(
                    key.code,
                    picker.selected,
                    picker.matches.len(),
                    picker.page_size.get(),
                );
            }
            KeyCode::Up | KeyCode::Char('k') => picker.selected = picker.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                picker.selected = (picker.selected + 1).min(picker.matches.len().saturating_sub(1))
            }
            KeyCode::Enter if key.kind != KeyEventKind::Repeat => {
                let action = select_git_worktree(browser, view, &picker);
                if view.git_focus && matches!(picker.purpose, WorktreePurpose::Commit(_)) {
                    view.worktree_picker = Some(picker);
                }
                return action;
            }
            _ => {}
        }
        view.worktree_picker = Some(picker);
        return Action::Continue;
    }
    if view.source_picker.is_none()
        && let Some(picker) = view.transcript_dialogs.picker.as_mut()
    {
        match key.code {
            KeyCode::Esc => view.transcript_dialogs.picker = None,
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                return Action::ReadProjectTranscript;
            }
            KeyCode::Char('r') if key.kind == KeyEventKind::Press => {
                return Action::OpenProjectTranscripts;
            }
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Char('j' | 'k') => picker.move_selection(key.code),
            _ => {}
        }
        return Action::Continue;
    }
    if let Some(modal) = view.worktree_create.as_mut() {
        if modal.key(key) {
            view.worktree_create = None;
        }
        return Action::Continue;
    }
    if let Some(info) = view.commit_info.as_mut() {
        match info.key(key) {
            crate::error_dialog::Event::Copy => info.copy_report(),
            crate::error_dialog::Event::Close => view.commit_info = None,
            crate::error_dialog::Event::None
            | crate::error_dialog::Event::FollowUp
            | crate::error_dialog::Event::DismissProjectPrompt => {}
        }
        return Action::Continue;
    }
    if let Some(changes) = view.working_changes_dialog.as_mut() {
        if changes.tree_key(key) {
            return Action::Continue;
        }
        if key.code == KeyCode::Char('r')
            && key.kind == KeyEventKind::Press
            && key.modifiers == KeyModifiers::NONE
        {
            changes.refresh(browser);
        } else {
            match changes.dialog.key(key) {
                crate::error_dialog::Event::Copy => changes.dialog.start_copy(),
                crate::error_dialog::Event::Close => view.working_changes_dialog = None,
                crate::error_dialog::Event::None
                | crate::error_dialog::Event::FollowUp
                | crate::error_dialog::Event::DismissProjectPrompt => {}
            }
        }
        return Action::Continue;
    }
    if let Some(info) = view.info.as_mut() {
        let session = info.session.key.clone();
        if key.kind == KeyEventKind::Press
            && key.modifiers.is_empty()
            && let Some(row) = view.stop_rows.get(&session)
        {
            match key.code {
                KeyCode::Char('d') if row.failure().is_some() => {
                    view.change_stop_rows(browser, |rows| {
                        rows.dismiss_failure(&session);
                    });
                    view.info = None;
                    return Action::CloseInformation;
                }
                KeyCode::Char('s') if row.in_progress() => {
                    drop(view.single_stop.take());
                    view.stop_rows.fail_pending("Stop cancelled.");
                    return Action::Continue;
                }
                _ => {}
            }
        }
        match info.dialog.key(key) {
            crate::error_dialog::Event::Copy => return Action::CopyInformation,
            crate::error_dialog::Event::Close => {
                view.info = None;
                return Action::CloseInformation;
            }
            crate::error_dialog::Event::None
            | crate::error_dialog::Event::FollowUp
            | crate::error_dialog::Event::DismissProjectPrompt => {
                return Action::Continue;
            }
        }
    }
    if view.session_jump_failure.is_some() {
        session_navigation::handle_jump_failure(browser, view, key);
        return Action::Continue;
    }
    if !view.help
        && let Some(mut picker) = view.open_sessions.take()
    {
        let rows = activity::rows(browser, &view.stop_rows);
        let keys = view.terminals.borrow().session_history();
        picker.history.reconcile(&keys);
        let index = picker.selection(&rows);
        let selected = picker.target(&rows);
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                if key.kind == KeyEventKind::Press {
                    picker.history.toggle(&keys, view);
                }
            }
            KeyCode::Esc => return Action::Continue,
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                if let Some(row) = selected {
                    let history = picker.history.focused;
                    view.open_sessions = Some(picker);
                    if history {
                        let id = view.terminals.borrow().hosted_session_id(&row.session.key);
                        return id.map_or(Action::Continue, |id| {
                            session_navigation::open_conversation_terminal(
                                browser,
                                view,
                                id,
                                row.session.key.clone(),
                            )
                        });
                    }
                    return open_conversation(browser, view, row.session.key.clone());
                }
            }
            KeyCode::Char('?') if key.kind == KeyEventKind::Press => {
                view.open_sessions = Some(picker);
                open_help(browser, view);
                return Action::Continue;
            }
            _ if stop_session_key(key) => {
                if let Some(row) = selected {
                    if !picker.history.focused {
                        picker.selected = Some(row.session.key.clone());
                    }
                    view.open_sessions = Some(picker);
                    return Action::OpenSessionRelease;
                }
            }
            KeyCode::Char('i') if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => {
                if let Some(row) = selected {
                    if !picker.history.focused {
                        picker.selected = Some(row.session.key.clone());
                    }
                    view.info = Some(InfoModal::for_view(browser, view, row.session.clone()));
                }
            }
            _ if picker.history.focused => {
                if key.modifiers.is_empty() {
                    picker.history.navigate(&keys, key.code);
                }
            }
            _ => {
                picker.selected = rows
                    .get(picker.navigate(&rows, index, key))
                    .map(|row| row.session.key.clone());
            }
        }
        view.open_sessions = Some(picker);
        return Action::Continue;
    }
    if let Some(modal) = view.folder_move.as_mut() {
        return modal.key(key);
    }
    if let Some(modal) = view.relink.as_mut() {
        if modal.busy {
            return if !modal.executing && key.code == KeyCode::Esc {
                Action::CancelRelink
            } else {
                Action::Continue
            };
        }
        if !modal.reviewing()
            && modal.picker.as_ref().is_some_and(|p| p.focus == 3)
            && matches!(key.code, KeyCode::Enter | KeyCode::Char(' '))
        {
            return Action::CancelRelink;
        }
        if modal.reviewing() {
            match key.code {
                KeyCode::Up | KeyCode::PageUp => {
                    view.relink_scroll = view.relink_scroll.saturating_sub(1);
                    return Action::Continue;
                }
                KeyCode::Down | KeyCode::PageDown => {
                    view.relink_scroll = view
                        .relink_scroll
                        .saturating_add(1)
                        .min(view.relink_scroll_limit.get());
                    return Action::Continue;
                }
                KeyCode::Home => {
                    view.relink_scroll = 0;
                    return Action::Continue;
                }
                KeyCode::End => {
                    view.relink_scroll = view.relink_scroll_limit.get();
                    return Action::Continue;
                }
                _ => {}
            }
        }
        if modal.reviewing() && matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            view.relink_back = !view.relink_back;
            return Action::Continue;
        }
        if modal.can_go_back()
            && (key.code == KeyCode::Esc
                || (view.relink_back && matches!(key.code, KeyCode::Enter | KeyCode::Char(' '))))
        {
            modal.standalone = None;
            modal.family = None;
            modal.preview = None;
            modal.error = None;
            view.relink_back = false;
            view.relink_scroll = 0;
            return Action::Continue;
        }
        if modal.reviewing()
            && view.relink_back
            && matches!(key.code, KeyCode::Enter | KeyCode::Char(' '))
        {
            return Action::CancelRelink;
        }
        if !modal.reviewing() && key.code != KeyCode::Esc {
            if let Some(picker) = modal.picker.as_mut() {
                modal.error = None;
                return if picker.key(&mut modal.input, key) {
                    Action::PreviewRelink
                } else {
                    Action::Continue
                };
            }
        }
        match key.code {
            KeyCode::Esc => view.relink = None,
            KeyCode::Char('e') if key.kind != KeyEventKind::Repeat && modal.family.is_some() => {
                if let Some(plan) = modal.family.as_mut() {
                    plan.processes.toggle();
                }
            }
            KeyCode::Char('u') if modal.recovery => return Action::RecoverRelink,
            KeyCode::Enter | KeyCode::Char(' ')
                if key.kind != KeyEventKind::Repeat
                    && (key.code == KeyCode::Enter || modal.reviewing()) =>
            {
                return if modal.reviewing() {
                    Action::ApplyRelink
                } else {
                    Action::PreviewRelink
                };
            }
            KeyCode::Backspace if !modal.reviewing() => {
                modal.input.pop();
            }
            KeyCode::Char(c)
                if !modal.reviewing() && !key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                modal.input.push(c)
            }
            _ => {}
        }
        return Action::Continue;
    }
    if view.session_recovery.is_some() {
        return session_recovery::handle_key(browser, view, key);
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return Action::Quit;
    }
    if let Some(destination) = view.creation_destination.as_mut() {
        if key.code == KeyCode::Esc
            || (destination.picker.focus == 3
                && matches!(key.code, KeyCode::Enter | KeyCode::Char(' ')))
        {
            view.creation_destination = None;
        } else if destination.picker.key(&mut destination.input, key)
            && key.kind != KeyEventKind::Repeat
        {
            view.creation_folder = destination.picker.selected.clone();
            view.creation_destination = None;
            view.source_control = 2;
            view.message = None;
        }
        return Action::Continue;
    }
    if let Some(selected) = view.source_picker.as_mut() {
        if key.kind == KeyEventKind::Repeat && key.code == KeyCode::Enter {
            return Action::Continue;
        }
        let sources = creation_sources(browser);
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => crate::modal::cycle(
                &mut view.source_control,
                &[true, true, !sources.is_empty(), view.new_session_dialog],
                key.code == KeyCode::BackTab,
            ),
            KeyCode::Enter | KeyCode::Char(' ')
                if view.source_control == 3 && view.new_session_dialog =>
            {
                if let Some(folder) = &view.creation_folder {
                    view.creation_destination = Some(CreationDestination {
                        input: folder.to_str().unwrap_or_default().to_owned(),
                        picker: crate::path_picker::Picker::new(folder.clone()),
                    });
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') if view.source_control == 1 => {
                view.source_picker = None;
                view.new_session_dialog = false;
                view.creation_folder = None;
                view.transcript_dialogs.continuation = None;
                view.pending_worktree_target = None;
            }
            KeyCode::Char(' ') if view.source_control == 2 => {
                let source = sources.get(*selected).copied();
                if !view.new_session_dialog {
                    view.source_picker = None;
                }
                if let Some(source) = source {
                    return accept_creation_source(view, source);
                }
            }
            KeyCode::Esc => {
                view.source_picker = None;
                view.new_session_dialog = false;
                view.creation_folder = None;
                view.transcript_dialogs.continuation = None;
                view.pending_worktree_target = None;
            }
            KeyCode::Up => *selected = selected.saturating_sub(1),
            KeyCode::Down => *selected = (*selected + 1).min(sources.len().saturating_sub(1)),
            KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End => {
                *selected = list_index(
                    key.code,
                    *selected,
                    sources.len(),
                    view.source_page_size.get(),
                );
            }
            KeyCode::Enter => {
                let source = sources.get(*selected).copied();
                if !view.new_session_dialog {
                    view.source_picker = None;
                }
                if let Some(source) = source {
                    return accept_creation_source(view, source);
                }
            }
            _ => {}
        }
        return Action::Continue;
    }
    if view.help {
        let plain_char = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        let edited = match key.code {
            KeyCode::Esc if key.kind == KeyEventKind::Press && !view.help_query.is_empty() => {
                view.help_query.clear();
                true
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                view.help_query.clear();
                true
            }
            KeyCode::Backspace => {
                view.help_query.pop();
                true
            }
            KeyCode::Char(c) if plain_char && c != '?' && (c != ' ' || view.help_control == 0) => {
                view.help_query.push(c);
                true
            }
            _ => false,
        };
        if edited {
            view.help_selected = 0;
            view.help_control = 0;
            view.help_page.get_mut().clear();
            return Action::Continue;
        }
        let entries = filtered_menu_entries(browser, view);
        view.help_selected = view.help_selected.min(entries.len().saturating_sub(1));
        let selected_command = entries.get(view.help_selected).map(|entry| entry.command);
        let action_enabled =
            selected_command.is_some_and(|command| unavailable(command, browser, view).is_none());
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => crate::modal::cycle(
                &mut view.help_control,
                &[true, true, action_enabled],
                key.code == KeyCode::BackTab,
            ),
            KeyCode::Esc if key.kind == KeyEventKind::Press => view.help = false,
            KeyCode::Char('?') if plain_char => view.help = false,
            KeyCode::Up => view.help_selected = view.help_selected.saturating_sub(1),
            KeyCode::Down => {
                view.help_selected = (view.help_selected + 1).min(entries.len().saturating_sub(1));
            }
            KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End => {
                view.help_selected =
                    view.help_page
                        .borrow()
                        .select(key.code, view.help_selected, entries.len());
            }
            KeyCode::Enter | KeyCode::Char(' ')
                if plain_char && key.kind != KeyEventKind::Repeat =>
            {
                if view.help_control == 1 {
                    view.help = false;
                } else if let Some(command) = selected_command.filter(|_| action_enabled) {
                    view.help = false;
                    return execute_command(command, browser, view);
                }
            }
            _ => {}
        }
        return Action::Continue;
    }
    let workspace = view.workspace_search_visible();
    let list_command = workspace
        && view.search_control == 4
        && matches!(key.code, KeyCode::Delete | KeyCode::F(_));
    if view.editing && !list_command {
        let results = search_rows(browser, view);
        let terminals = workspace_terminals(browser, view, &results);
        if workspace {
            match key.code {
                KeyCode::Char('?') if (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                    return execute_command(Command::Help, browser, view);
                }
                KeyCode::Enter | KeyCode::Char(' ') if matches!(view.search_control, 6 | 7) => {
                    if key.kind == KeyEventKind::Press {
                        let command = if view.search_control == 6 {
                            Command::Create
                        } else {
                            Command::CreateWorktree
                        };
                        return execute_command(command, browser, view);
                    }
                    return Action::Continue;
                }
                KeyCode::Tab | KeyCode::BackTab => {
                    let controls = [0, 3, 4, 6, 7];
                    let mut i = controls
                        .iter()
                        .position(|c| *c == view.search_control)
                        .unwrap_or(0);
                    crate::modal::cycle(
                        &mut i,
                        &[
                            true,
                            true,
                            true,
                            unavailable(Command::Create, browser, view).is_none(),
                            worktree_unavailable(browser, view).is_none(),
                        ],
                        key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT),
                    );
                    view.search_control = controls[i];
                    return Action::Continue;
                }
                KeyCode::Down if view.search_control == 0 => {
                    if !results.is_empty() || !terminals.is_empty() {
                        view.search_control = 4;
                        view.search_selected = results.first().map(|row| row.key.clone());
                        view.selected_session_terminal = terminals
                            .first()
                            .filter(|_| results.is_empty())
                            .map(|row| row.id);
                    }
                    return Action::Continue;
                }
                KeyCode::Up
                    if view.search_control == 4
                        && search_index(view, &results, &terminals).unwrap_or(0) == 0 =>
                {
                    view.search_control = 0;
                    return Action::Continue;
                }
                KeyCode::Char(' ') if view.search_control == 3 => {}
                KeyCode::Char(_) if (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                    view.search_control = 0;
                    view.selected_session_terminal = None;
                }
                _ => {}
            }
        }
        let index = search_index(view, &results, &terminals);
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                // Follow the visual order: query, deep search, Cancel, Open.
                let controls = [0, 3, 1, 2];
                let mut index = controls
                    .iter()
                    .position(|c| *c == view.search_control)
                    .unwrap_or(0);
                crate::modal::cycle(
                    &mut index,
                    &[true, true, true, !results.is_empty()],
                    key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT),
                );
                view.search_control = controls[index];
            }
            KeyCode::Char('d') if !workspace && key.modifiers.contains(KeyModifiers::CONTROL) => {
                browser.deep_search = !browser.deep_search;
                view.search_selected = None;
            }
            KeyCode::Enter | KeyCode::Char(' ') if view.search_control == 3 => {
                browser.deep_search = !browser.deep_search;
                view.search_selected = None;
            }
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' ')
                if key.code == KeyCode::Esc || view.search_control == 1 =>
            {
                view.editing = false;
                view.message = None;
            }
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End => {
                let next = view.search_page.borrow().select(
                    key.code,
                    index.unwrap_or(0),
                    results.len() + terminals.len(),
                );
                view.selected_session_terminal = next
                    .checked_sub(results.len())
                    .and_then(|i| terminals.get(i))
                    .map(|t| t.id);
                view.search_selected = results.get(next).map(|s| s.key.clone());
            }
            KeyCode::Enter | KeyCode::Char(' ')
                if key.kind == KeyEventKind::Press
                    && (key.code == KeyCode::Enter || view.search_control == 2) =>
            {
                let Some(index) = index else {
                    return Action::Continue;
                };
                if let Some(terminal) = index
                    .checked_sub(results.len())
                    .and_then(|i| terminals.get(i))
                {
                    session_navigation::open(browser, view, terminal.id);
                    return Action::Continue;
                }
                if let Some(session) = results.get(index) {
                    view.search_selected = Some(session.key.clone());
                    return open_conversation(browser, view, session.key.clone());
                }
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                view.search_query.clear();
                view.search_selected = None;
            }
            KeyCode::Backspace => {
                view.search_query.pop();
                view.search_selected = None;
            }
            KeyCode::Char(c)
                if view.search_control == 0
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                view.search_query.push(c);
                view.search_selected = None;
            }
            _ => {}
        }
        return Action::Continue;
    }
    if view.workspace_actions_focused() && key.modifiers.is_empty() {
        match key.code {
            KeyCode::Enter | KeyCode::Char(' ') => {
                if key.kind == KeyEventKind::Press {
                    open_help(browser, view);
                }
                return Action::Continue;
            }
            KeyCode::Down
            | KeyCode::Up
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Char('j' | 'k') => return Action::Continue,
            _ => {}
        }
    }
    if view.git_details_visible && view.git_details_focused && key.modifiers == KeyModifiers::NONE {
        if view.working_changes.is_some() {
            sync_git_details(browser, view);
        }
        if view
            .working_changes
            .as_mut()
            .is_some_and(|pane| pane.key(key))
        {
            return Action::Continue;
        }
        if matches!(
            key.code,
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('i')
        ) {
            if key.kind == KeyEventKind::Press {
                view.git_details_focused = false;
            }
            return Action::Continue;
        }
        if matches!(key.code, KeyCode::Enter | KeyCode::Char(' ')) {
            if key.kind == KeyEventKind::Press
                && let Some(info) = view.git_details.as_mut()
            {
                info.copy_hash();
            }
            return Action::Continue;
        }
        if matches!(
            key.code,
            KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::Char('1' | '2' | '3' | 'j' | 'k' | 'c' | 'y')
        ) {
            if let Some(info) = view.git_details.as_mut() {
                if matches!(info.key(key), crate::error_dialog::Event::Copy) {
                    info.copy_report();
                }
            }
            return Action::Continue;
        }
    }
    if view.drawer_open && key.code == KeyCode::Right && key.modifiers == KeyModifiers::NONE {
        if key.kind == KeyEventKind::Press {
            if view.git_details_visible {
                view.git_details_focused = true;
            } else if view.context() == 0 {
                return execute_command(Command::ExpandFolderOrFocusSessions, browser, view);
            } else {
                view.select_workspace_mode(browser, 1);
            }
        }
        return Action::Continue;
    }
    if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
        let command = if key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT)
        {
            Command::CyclePaneBack
        } else {
            Command::CyclePane
        };
        return execute_command(command, browser, view);
    }
    if key.code == KeyCode::Char('z') && key.modifiers == KeyModifiers::NONE && view.context() == 0
    {
        if key.kind == KeyEventKind::Press {
            return execute_command(Command::FolderFocus, browser, view);
        }
        return Action::Continue;
    }
    if key.modifiers.contains(KeyModifiers::ALT) {
        return Action::Continue;
    }
    if stop_session_key(key) {
        if view.chooser_open() && key.code == KeyCode::Delete {
            // Projects selects folders. Require an explicit session selection
            // in Activity before allowing any shutdown.
            let selected = view.folder_rows(browser).iter().find_map(|row| match row {
                FolderPaneRow::Conversation { key, group, .. } if group == &browser.folder => {
                    Some(key.clone())
                }
                _ => None,
            });
            if selected.is_some() {
                view.open_sessions = Some(OpenSessionPicker {
                    selected,
                    ..Default::default()
                });
                view.stop_notice =
                    Some(("Select a session and press Delete to stop it.".into(), None));
            } else {
                view.stop_notice = Some(("No open sessions in the selected folder.".into(), None));
            }
            return Action::Continue;
        }
        let command = if view.context() == 0 && view.folder_child(browser).is_none() {
            match key.code {
                KeyCode::Delete => Command::DiscardWorktree,
                KeyCode::Char('u' | 'U') => Command::ReleaseFolderSessions,
                _ => Command::ReleaseSession,
            }
        } else {
            Command::ReleaseSession
        };
        return execute_command(command, browser, view);
    }
    if view.git_focus {
        let command = match key.code {
            KeyCode::Char('b') => Command::GitToggle,
            KeyCode::Esc => Command::GitReturn,
            KeyCode::Char('q') => Command::Quit,
            KeyCode::Char('r') => Command::Refresh,
            KeyCode::Char('?') => Command::Help,
            _ if view.git_hidden || view.git_size_limited || view.folder_navigation.pending() => {
                return Action::Continue;
            }
            KeyCode::Enter
                if key.kind == KeyEventKind::Press
                    && selected_working_changes(browser, view).is_some() =>
            {
                Command::CommitInfo
            }
            KeyCode::Enter
                if key.kind == KeyEventKind::Press
                    && view.git_sessions.get_mut().branch_name().is_some() =>
            {
                Command::CopyGitBranch
            }
            KeyCode::Enter if key.kind != KeyEventKind::Repeat => Command::GitSelectWorktree,
            KeyCode::Char('w') => Command::CreateWorktree,
            KeyCode::Char('F') => Command::ForkSession,
            KeyCode::Char('m') if detached_git_session(browser, view) => Command::Relink,
            KeyCode::Char('i') if selected_git_session(browser, view).is_some() => Command::Info,
            KeyCode::Char('i') => Command::CommitInfo,
            KeyCode::Up | KeyCode::Down if key.modifiers == KeyModifiers::CONTROL => {
                if view.git_details_focused {
                    return Action::Continue;
                }
                if key.code == KeyCode::Up {
                    Command::GitPreviousMerge
                } else {
                    Command::GitNextMerge
                }
            }
            KeyCode::Up | KeyCode::Char('k') => Command::GitUp,
            KeyCode::Down | KeyCode::Char('j') => Command::GitDown,
            KeyCode::Left | KeyCode::Char('h') => Command::GitLeft,
            KeyCode::Char('l') => Command::GitRight,
            KeyCode::PageUp => Command::GitPageUp,
            KeyCode::PageDown => Command::GitPageDown,
            KeyCode::Home => Command::GitHome,
            KeyCode::End => Command::GitEnd,
            KeyCode::Char('f') => Command::GitFollow,
            _ => return Action::Continue,
        };
        return execute_command(command, browser, view);
    }
    let command = match key.code {
        KeyCode::Char('?') => {
            open_help(browser, view);
            return Action::Continue;
        }
        KeyCode::Char('q') => Command::Quit,
        KeyCode::Char('/') => Command::Search,
        KeyCode::Char('r') => Command::Refresh,
        KeyCode::Char('i') if view.focus == 0 && view.folder_child(browser).is_none() => {
            Command::WorktreeInfo
        }
        KeyCode::Char('i') => Command::Info,
        KeyCode::Char('F') => Command::ForkSession,
        KeyCode::Char('n') if view.focus == 1 => Command::Create,
        KeyCode::Char('n') if view.focus == 0 => Command::Create,
        KeyCode::Char('m') if view.focus == 1 => Command::Relink,
        KeyCode::Char('b') if view.focus == 0 => Command::FolderToggle,
        KeyCode::Char('m') if view.focus == 0 => Command::MoveFolder,
        KeyCode::Char('w') if view.focus == 0 => Command::CreateWorktree,
        KeyCode::Char('A' | 'a')
            if view.focus == 1
                && key.kind == KeyEventKind::Press
                && (key.modifiers == KeyModifiers::SHIFT
                    || (key.code == KeyCode::Char('A') && key.modifiers.is_empty())) =>
        {
            Command::ArchiveSession
        }
        KeyCode::Delete
            if view.context() == 1
                && key.kind == KeyEventKind::Press
                && key.modifiers == KeyModifiers::SHIFT =>
        {
            Command::DeleteSession
        }
        KeyCode::Char('D') if view.discard_recovery_root.is_some() => Command::RecoverDiscard,
        KeyCode::Char('u') => Command::Recover,
        KeyCode::Char('a') => Command::Archives,
        KeyCode::Char('l') if view.focus == 0 => Command::FolderRight,
        KeyCode::Left | KeyCode::Char('h') if view.focus == 0 => Command::FolderLeft,
        KeyCode::Left if view.focus == 1 => Command::CyclePane,
        KeyCode::Backspace if view.focus == 1 => Command::PreviousPane,
        KeyCode::Esc => Command::PreviousPane,
        KeyCode::Up if key.modifiers == KeyModifiers::CONTROL && view.focus == 0 => {
            Command::PreviousSessionFolder
        }
        KeyCode::Down if key.modifiers == KeyModifiers::CONTROL && view.focus == 0 => {
            Command::NextSessionFolder
        }
        KeyCode::Up | KeyCode::Char('k') => Command::PreviousItem,
        KeyCode::Down | KeyCode::Char('j') => Command::NextItem,
        KeyCode::PageUp => Command::PageUp,
        KeyCode::PageDown => Command::PageDown,
        KeyCode::Home => Command::FirstItem,
        KeyCode::End => Command::LastItem,
        KeyCode::Enter if key.kind == KeyEventKind::Repeat => return Action::Continue,
        KeyCode::Enter if view.focus == 0 => match view.folder_child(browser) {
            Some(_) => Command::OpenFolderSession,
            None => Command::EnterFolder,
        },
        KeyCode::Enter if view.session_create_selected(browser) => Command::Create,
        KeyCode::Enter
            if view.focus == 1
                && view.selected_session_terminal(browser).is_none()
                && browser.visible().is_empty() =>
        {
            Command::EnterFolder
        }
        KeyCode::Enter => Command::Resume,
        _ => return Action::Continue,
    };
    execute_command(command, browser, view)
}

fn execute_command(command: Command, browser: &mut Browser, view: &mut View) -> Action {
    if command.targets_session_row() && view.context() == 1 && view.session_create_selected(browser)
    {
        return Action::Continue;
    }
    if view.context() == 1
        && matches!(command, Command::ArchiveSession | Command::DeleteSession)
        && view.selected_session_terminal(browser).is_some()
    {
        return Action::Continue;
    }
    if git_preview_blocked(browser, view)
        && matches!(
            command,
            Command::GitSelectWorktree
                | Command::CopyGitBranch
                | Command::CommitInfo
                | Command::GitUp
                | Command::GitDown
                | Command::GitPreviousMerge
                | Command::GitNextMerge
                | Command::GitPageUp
                | Command::GitPageDown
                | Command::GitHome
                | Command::GitEnd
                | Command::GitFollow
                | Command::GitLeft
                | Command::GitRight
        )
    {
        return Action::Continue;
    }
    if git_preview_blocked(browser, view) && view.git_focus && command == Command::CreateWorktree {
        return Action::Continue;
    }
    if view.context() == 0 && view.folders_hidden && !available_when_folders_hidden(command) {
        return Action::Continue;
    }
    if view.context() == 0
        && matches!(
            command,
            Command::MoveFolder
                | Command::DiscardWorktree
                | Command::ReleaseSession
                | Command::ReleaseFolderSessions
        )
        && let Some(reason) = unavailable(command, browser, view)
    {
        view.message = Some(reason);
        return Action::Continue;
    }
    let previous_context = view.context();
    match command {
        Command::ActivityKey(key) => {
            if unavailable(command, browser, view).is_none() {
                return handle_workspace_key(browser, view, key);
            }
        }

        Command::ToggleDrawer => view.toggle_drawer(),
        Command::SwapSession(_, source) => {
            if let Some(destination) = view.help_entries.as_ref().and_then(|entries| {
                entries
                    .iter()
                    .find(|entry| entry.command == command)?
                    .destination
                    .clone()
            }) {
                session_navigation::swap(view, source, destination);
            }
            return Action::Continue;
        }
        Command::MoveToSession(_) | Command::SpectateSession(_) => {
            if let Some(target) = view.help_entries.as_ref().and_then(|entries| {
                entries
                    .iter()
                    .find(|entry| entry.command == command)?
                    .destination
                    .as_ref()
                    .map(crate::terminal_host::Destination::navigation_target)
            }) {
                if matches!(command, Command::MoveToSession(_)) {
                    session_navigation::open_target(browser, view, target);
                } else {
                    session_navigation::spectate(browser, view, target);
                }
            }
            return Action::Continue;
        }
        Command::BackgroundTerminal => {
            view.select_workspace_mode(browser, 1);
        }
        Command::CopyGitBranch => {
            if let Some(name) = selected_git_branch(browser, view) {
                view.git_branch_copy_request = Some(name);
            }
            return Action::Continue;
        }
        Command::GitSelectWorktree => {
            if view.git_hidden
                || view.git_size_limited
                || selected_working_changes(browser, view).is_some()
            {
                return Action::Continue;
            }
            if let Some(annotation) = selected_git_session(browser, view) {
                return open_conversation(browser, view, annotation.session.key);
            }
            if let Some(stash) = view
                .history
                .rows
                .get(view.history.selected)
                .and_then(|row| row.stash.as_ref())
            {
                view.message = Some(format!(
                    "Saved stash {} · based on {} · shown read-only",
                    stash.selectors.join(", "),
                    &stash.base[..stash.base.len().min(7)]
                ));
                return Action::Continue;
            }
            let Some(repository) = view.history.repository() else {
                return Action::Continue;
            };
            let Some(oid) = view
                .history
                .rows
                .get(view.history.selected)
                .and_then(|row| row.oid.clone())
            else {
                return Action::Continue;
            };
            match matching_worktrees(browser, &repository, &oid) {
                Ok(matches) if matches.is_empty() => {
                    view.message = Some("No worktree is checked out at this commit.".into())
                }
                Ok(matches) => {
                    let picker = WorktreePicker {
                        offset: Default::default(),
                        repository,
                        purpose: WorktreePurpose::Commit(oid),
                        matches,
                        selected: 0,
                        page_size: Default::default(),
                    };
                    if picker.matches.len() == 1 {
                        return select_git_worktree(browser, view, &picker);
                    } else {
                        view.message = None;
                        view.worktree_picker = Some(picker);
                    }
                }
                Err(message) => view.message = Some(message),
            }
        }
        Command::DiscardWorktree => {
            if !view.chooser_open() && crate::worktree_discard_ui::selected(browser).is_some() {
                return Action::OpenDiscard;
            }
        }
        Command::ArchiveSession if view.context() == 1 => return Action::ArchiveSession,
        Command::ArchiveSession => {}
        Command::DeleteSession if view.context() == 1 => return Action::OpenSessionDelete,
        Command::DeleteSession => {}
        Command::ReleaseSession | Command::ReleaseFolderSessions => {
            if let Some(reason) = unavailable(command, browser, view) {
                view.stop_error(browser, reason);
                return Action::Continue;
            }
            return if command == Command::ReleaseFolderSessions {
                Action::OpenFolderSessionsRelease
            } else {
                Action::OpenSessionRelease
            };
        }
        Command::RecoverDiscard => return Action::RecoverDiscard,
        Command::CreateProject if !view.chooser_open() => return Action::CreateProject,
        Command::CreateProject => {}
        Command::NewProjectSession => return Action::NewProjectSession,
        Command::OpenProjectTranscripts => return Action::OpenProjectTranscripts,
        Command::CreateWorktree => {
            if unavailable(command, browser, view).is_some() {
                return Action::Continue;
            }
            if let FolderFilter::Path(path) = &browser.folder {
                let commit = if view.git_focus {
                    view.history
                        .rows
                        .get(view.history.selected)
                        .and_then(|row| row.oid.clone())
                } else {
                    None
                };
                view.pending_worktree_target = Some((path.clone(), commit));
                let sources = creation_sources(browser);
                if let [source] = sources.as_slice() {
                    return accept_creation_source(view, *source);
                }
                view.source_picker = Some(0);
                view.source_control = 0;
            }
        }

        Command::FolderToggle | Command::GitToggle => {}
        Command::GitReturn => {
            if view.drawer_open {
                view.toggle_drawer();
            }
        }
        Command::GitLeft => view.history.scroll_horizontal(false),
        Command::GitRight => view.history.scroll_horizontal(true),
        Command::GitFollow => {
            view.git_sessions.borrow_mut().follow();
            view.history.follow();
        }
        Command::GitPreviousMerge | Command::GitNextMerge => {
            let mut presentation = view.git_sessions.borrow_mut();
            presentation.sync_with_retained(browser, &view.history, view.stop_rows.sessions());
            presentation.jump_to_merge(command == Command::GitNextMerge, &mut view.history);
        }
        Command::GitUp
        | Command::GitDown
        | Command::GitPageUp
        | Command::GitPageDown
        | Command::GitHome
        | Command::GitEnd => {
            use crate::git_history::Movement;
            let mut presentation = view.git_sessions.borrow_mut();
            presentation.sync_with_retained(browser, &view.history, view.stop_rows.sessions());
            presentation.navigate(
                match command {
                    Command::GitUp => Movement::Up,
                    Command::GitDown => Movement::Down,
                    Command::GitPageUp => Movement::PageUp,
                    Command::GitPageDown => Movement::PageDown,
                    Command::GitHome => Movement::Home,
                    _ => Movement::End,
                },
                &mut view.history,
            );
        }

        Command::Bindings => {
            view.binding_editor = Some(bindings::Editor::open(view));
        }
        Command::Help => {
            open_help(browser, view);
        }
        Command::CommitDetailsKey(code) => {
            if let Some(pane) = &mut view.working_changes {
                pane.key(KeyEvent::new(code, KeyModifiers::NONE));
            } else if let Some(info) = view.git_details.as_mut() {
                if matches!(
                    info.key(KeyEvent::new(code, KeyModifiers::NONE)),
                    crate::error_dialog::Event::Copy
                ) {
                    info.copy_report();
                }
            }
        }
        Command::CommitInfo => {
            if let Some(root) = selected_working_changes(browser, view) {
                if view.git_details_visible {
                    sync_git_details(browser, view);
                    view.git_details_focused = !view.git_details_focused;
                } else {
                    view.working_changes_dialog = Some(working_changes::Dialog::new(root, browser));
                }
            } else if let Some((repository, oid)) = selected_commit(browser, view) {
                if view.git_details_visible {
                    sync_git_details(browser, view);
                    view.git_details_focused = !view.git_details_focused;
                } else {
                    view.commit_info = Some(crate::commit_info::Dialog::new(repository, oid));
                }
            } else {
                view.message = Some("Select a visible Git commit first.".into());
            }
        }
        Command::Info => match selected_or_retained_session(browser, view) {
            Ok(session) => view.info = Some(InfoModal::for_view(browser, view, session)),
            Err(reason) => view.message = Some(reason),
        },
        Command::WorktreeInfo => {
            if let Some(path) = selected_checkout(browser) {
                view.error_dialog = Some(crate::error_dialog::ErrorDialog::information(
                    "Worktree information",
                    format!(
                        "{}\n\nUncommitted changes: {}\n\n* marks staged, unstaged, or untracked changes. Ignored files are excluded.",
                        path.display(),
                        worktree_status_description(browser, path)
                    ),
                ));
            }
        }
        Command::OpenSessions => {
            let rows = activity::rows(browser, &view.stop_rows);
            let current = match view.context() {
                0 => view
                    .folder_child(browser)
                    .and_then(FolderChild::key)
                    .cloned(),
                2 => selected_git_session(browser, view).map(|row| row.session.key),
                _ => view
                    .terminal_focused()
                    .then(|| {
                        view.checkout_preview_owner(browser)
                            .and_then(|owner| owner.key)
                    })
                    .flatten()
                    .filter(|key| rows.iter().any(|row| &row.session.key == key))
                    .or_else(|| browser.selected.clone()),
            };
            view.open_sessions = Some(OpenSessionPicker {
                selected: current
                    .filter(|key| rows.iter().any(|row| &row.session.key == key))
                    .or_else(|| rows.first().map(|row| row.session.key.clone())),
                ..OpenSessionPicker::default()
            });
        }
        Command::OpenSessionRecovery => {
            view.session_recovery = Some(session_recovery::Picker::default());
            view.mouse_scroll.remove(mouse::Surface::SessionRecovery);
        }
        Command::OpenFolderSession => {
            if view.chooser_open() {
                return Action::Continue;
            }
            match view.folder_child(browser).cloned() {
                Some(FolderChild::Conversation(key)) => {
                    return open_conversation(browser, view, key);
                }
                Some(child) => focus_child_in_sessions(browser, view, child),
                None => {}
            }
            return Action::Continue;
        }
        Command::ToggleSubagents => {
            if let Some((key, group)) = selected_subagent_group(browser, view) {
                browser.subagent_groups.insert(key, !group.expanded);
                view.folder_rows_snapshot = None;
                view.mouse_scroll.remove(mouse::Surface::Folders);
                view.mouse_scroll.remove(mouse::Surface::Sessions);
                view.mouse_scroll.remove(mouse::Surface::Git);
            }
        }
        Command::Quit => return Action::Quit,
        Command::Relink => return Action::OpenRelink,
        Command::ForkSession => return Action::OpenFork,
        Command::MoveFolder if !view.chooser_open() => return Action::OpenFolderMove,
        Command::MoveFolder => {}
        Command::Recover => {
            if view.recovery_available {
                return Action::RecoverRelink;
            }
        }
        Command::Search => {
            if !view.select_workspace_mode(browser, 1) {
                return Action::Continue;
            }
            view.search_page.get_mut().clear();
            view.editing = true;
            view.search_control = 0;
            view.search_query.clear();
            view.search_selected = None;
        }
        Command::Refresh => {
            if let Some(pane) = &mut view.working_changes {
                pane.refresh(browser);
            }
            if let Some(info) = &view.git_details {
                view.git_details_tab = info.selected_tab();
            }
            view.git_details_key = None;
            return Action::Refresh;
        }
        Command::Archives => browser.include_archived = !browser.include_archived,
        Command::CyclePane | Command::CyclePaneBack => {
            if view.git_details_visible {
                view.git_details_focused = !view.git_details_focused;
            } else if view.drawer_open {
                if let Some(focus) = view.actions_focus_mut() {
                    *focus = !*focus;
                    view.project_filter = Default::default();
                }
            } else if view.terminals.borrow().active.is_none() {
                view.show_workspace_tab(0);
            }
        }
        Command::PaneUp | Command::PaneDown | Command::PaneLeft | Command::PaneRight => {
            let forward = matches!(command, Command::PaneDown | Command::PaneRight);
            if view.git_details_visible {
                view.git_details_focused = forward;
            } else {
                view.cycle_workspace_tab(browser, forward);
            }
        }
        Command::EnterFolder if view.chooser_open() => {
            if let FolderFilter::Path(path) = &browser.folder {
                view.request_workspace(path.clone());
            }
        }
        Command::EnterFolder => return enter_folder(browser, view),
        Command::PreviousPane => {
            view.message = None;
        }
        Command::PreviousSessionFolder | Command::NextSessionFolder => {
            view.jump_session_folder(browser, command == Command::NextSessionFolder);
        }
        Command::PreviousItem | Command::NextItem | Command::PageUp | Command::PageDown => {
            let direction = if matches!(command, Command::PreviousItem | Command::PageUp) {
                -1
            } else {
                1
            };
            let page = match command {
                Command::PageUp | Command::PageDown if view.focus == 0 => {
                    view.folder_page_size.get()
                }
                Command::PageUp | Command::PageDown => view.session_page_size.get(),
                _ => 1,
            };
            let delta = direction * page.max(1) as isize;
            match view.focus {
                0 => {
                    let rows = view.folder_rows(browser);
                    let current = view.folder_selection(browser, &rows);
                    if let Some(row) = workspace_folder_navigation(&rows, current, delta, |row| {
                        !view.chooser_open() || row.workspace_cursor_target(browser)
                    }) {
                        view.select_folder_row(browser, row);
                    }
                }
                1 => select_session_choice(browser, view, |current, last| {
                    current.saturating_add_signed(delta).min(last)
                }),
                _ => {}
            }
        }
        Command::FirstItem | Command::LastItem => {
            let first = command == Command::FirstItem;
            match view.focus {
                0 => {
                    let rows = view.folder_rows(browser);
                    let delta = if first { isize::MIN } else { isize::MAX };
                    if let Some(row) = workspace_folder_navigation(&rows, None, delta, |row| {
                        !view.chooser_open() || row.workspace_cursor_target(browser)
                    }) {
                        view.select_folder_row(browser, row);
                    }
                }
                1 => {
                    select_session_choice(browser, view, |_, last| if first { 0 } else { last });
                }
                _ => {}
            }
        }
        Command::FolderFocus => browser.toggle_folder_focus(),
        Command::ExpandFolderOrFocusSessions => {
            if let Some(child) = view.folder_child(browser).cloned() {
                focus_child_in_sessions(browser, view, child);
            } else {
                browser.expand_selected_folder_with_children();
            }
            return Action::Continue;
        }
        Command::FolderLeft | Command::FolderRight => {
            if view.folder_child(browser).is_some() {
                if command == Command::FolderLeft {
                    view.folder_navigation.selected_child = None;
                }
                return Action::Continue;
            }
            let FolderFilter::Path(path) = browser.folder.clone() else {
                return Action::Continue;
            };
            let rows = browser.folder_rows();
            let Some(index) = rows.iter().position(|row| row.filter == browser.folder) else {
                return Action::Continue;
            };
            let depth = rows[index].depth;
            if command == Command::FolderRight {
                browser.expanded.insert(path);
            } else if !browser.expanded.remove(&path) {
                if let Some(parent) = rows[..index]
                    .iter()
                    .rev()
                    .find(|row| row.depth < depth && matches!(row.filter, FolderFilter::Path(_)))
                {
                    if !view.chooser_open() {
                        view.search_selected = None;
                        view.selected_session_terminal = None;
                    }
                    browser.select_folder(parent.filter.clone());
                }
            }
        }
        Command::Create => return create_session(browser, view),
        Command::Resume if view.drawer_open && view.context() == 1 && view.editing => {
            if let Some(row) = selected_saved_row(browser, view) {
                return open_conversation(browser, view, row.key);
            }
            return Action::Continue;
        }
        Command::Resume => {
            if view.context() == 1
                && let Some(id) = view.selected_session_terminal(browser)
            {
                session_navigation::open(browser, view, id);
                return Action::Continue;
            }
            if let Some(key) = browser.selected.clone() {
                let hosted = view.terminals.borrow().hosted_session_id(&key);
                if let Some(id) = hosted {
                    return session_navigation::open_conversation_terminal(browser, view, id, key);
                }
            }
            if selected_session(browser).is_some_and(|s| {
                crate::domain::classify_folder(s.cwd.as_deref())
                    == crate::domain::FolderStatus::Unlinked
            }) {
                show_terminal(view);
                return Action::OpenRelink;
            }
            return Action::ResumeSelected;
        }
    }
    if previous_context != 0 && view.context() == 0 {
        view.folders_hidden = false;
        if let Some((session_folder, parent)) = view.folder_navigation.return_from_sessions.take()
            && matches!(&browser.folder, FolderFilter::Path(path) if path == &session_folder)
        {
            view.folder_navigation.selected_child = None;
            browser.select_folder(FolderFilter::Path(parent));
        }
    }
    browser.reconcile(0);
    Action::Continue
}

struct PendingResume {
    origin: FolderFilter,
    task: tokio::task::JoinHandle<Result<crate::domain::ResumeCommand, String>>,
    observed_cwd: Option<std::path::PathBuf>,
}
impl Drop for PendingResume {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn save_folder(browser: &mut Browser, folder: Option<&std::path::Path>, view: &mut View) {
    if let (Some(file), Some(folder)) = (&browser.state_path, folder) {
        if let Err(error) = crate::state::save_context(
            file,
            folder,
            browser
                .launch_folder
                .as_deref()
                .map(|launch| (launch, browser.focus_root.as_deref())),
        ) {
            let warning = format!("Could not save browser state: {error}");
            view.message = Some(warning.clone());
            browser.state_warning = Some(warning);
        }
    }
}

fn track_startup_wait(
    trace: &crate::startup_trace::Trace,
    span: &mut Option<crate::startup_trace::Span>,
    stage: &'static str,
    pending: bool,
) {
    if pending {
        span.get_or_insert_with(|| trace.span(stage));
    } else if let Some(span) = span.take() {
        span.finish("ok", None);
    }
}

pub async fn run(browser: Browser) -> Result<(), Box<dyn std::error::Error>> {
    run_with_startup_trace(browser, Default::default()).await
}

#[doc(hidden)]
pub async fn run_with_startup_trace(
    browser: Browser,
    trace: crate::startup_trace::Trace,
) -> Result<(), Box<dyn std::error::Error>> {
    run_with_preview_config(browser, trace, Default::default()).await
}

#[doc(hidden)]
pub async fn run_with_preview_config(
    browser: Browser,
    trace: crate::startup_trace::Trace,
    config: Option<std::path::PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    run_with_browser_settings(browser, trace, config, None).await
}

#[doc(hidden)]
pub async fn run_with_browser_settings(
    mut browser: Browser,
    mut trace: crate::startup_trace::Trace,
    config: Option<PathBuf>,
    settings: Option<crate::config::BrowserSettings>,
) -> Result<(), Box<dyn std::error::Error>> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("interactive browsing requires a terminal; use 'tracr list'".into());
    }
    let mut guard = TerminalGuard::default();
    let terminal_setup = trace.span("ui_terminal_setup");
    guard.activate()?;
    let mut input_reader = crate::terminal_input::Reader::default();
    let mut outer_focused = true;
    let mut prompt = finished::Prompt::default();
    let mut clipboard_copy: Option<(
        bool,
        tokio::task::JoinHandle<std::result::Result<(), String>>,
    )> = None;
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        previous(info);
    }));
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut terminal_images = crate::inline_terminal::kitty::Window::default();
    #[cfg(unix)]
    input_reader.query_activity_palette(io::stdout());
    terminal_setup.finish("ok", None);
    let mut content_search = crate::search::Search::default();
    let mut discovery = Discovery::new();
    let mut input_monitor = crate::activity_input::Monitor::default();
    let mut completions = match crate::completion::Completions::open(browser.state_path.as_deref())
    {
        Ok(store) => store,
        Err(err) => {
            browser.state_warning = Some(format!("Session completion history: {err}"));
            crate::completion::Completions::open(None)?
        }
    };
    discovery.enable_live();
    discovery.trace_startup(trace.clone());
    browser.invalidate_git();
    discovery.refresh(&mut browser);
    browser.enable_view_cache();
    let explicit_workspace = browser.requested_workspace.take();
    let mut last_folder = if explicit_workspace.is_some() {
        browser
            .state_path
            .as_deref()
            .and_then(|path| crate::state::load(path).ok().flatten())
    } else {
        browser.initial_folder.clone()
    };
    let mut view = View {
        workspace_startup_folder: match &browser.folder {
            FolderFilter::Path(path) => Some(path.clone()),
            _ => browser.launch_folder.clone(),
        },
        ..View::default()
    };
    view.show_workspace_tab(0);
    view.workspace.startup = explicit_workspace.is_some();
    view.workspace.pending = explicit_workspace;
    view.message = browser.state_warning.take();
    if let Some(settings) = settings {
        view.bindings = settings.bindings;
        view.error_dialog = settings.notice.map(|message| {
            crate::error_dialog::ErrorDialog::information("Configuration recovery", message)
        });
        view.checkout_preview.set_config(settings.writable_config);
    } else {
        let path = crate::config::Environment::capture()?.config_path(config.as_deref())?;
        view.bindings = bindings::Bindings::load(path.clone())
            .map_err(|e| format!("{}: {e}", path.display()))?;
        view.checkout_preview.set_config(config);
    }
    let host_protocol = Some(usize::from(crate::terminal_host::VERSION));
    let terminal_host_trace = trace.clone();
    let client = crate::terminal_host::Client::connect(|stage| trace.mark(stage, host_protocol));
    if let Some(reason) = client.unavailable_reason() {
        view.message = Some(reason.into());
    }
    let host = std::rc::Rc::new(std::cell::RefCell::new(client));
    let retry_terminal_host = || {
        host.borrow_mut().retry_startup(|stage| {
            terminal_host_trace.terminal_host(stage, crate::terminal_host::VERSION);
        })
    };
    let mut platform_discovery = session_navigation::PlatformDiscovery::default();
    let mut window_title = window_title::WindowTitle::new();
    *view.terminals.get_mut() = crate::inline_terminal::Manager::connected(host.clone(), false);
    view.session_preview.get_mut().terminals =
        crate::inline_terminal::Manager::connected(host.clone(), true);
    if let Some(path) = browser.state_path.as_deref() {
        match crate::state::drawer_shortcut_learned(path) {
            Ok(true) => {
                let mut reminder = view.drawer_reminder.get();
                reminder.learn();
                view.drawer_reminder.set(reminder);
            }
            Ok(false) => {}
            Err(error) => {
                let warning = format!("Could not read drawer shortcut preference: {error}");
                view.message = Some(warning.clone());
                browser.state_warning = Some(warning);
            }
        }
    }
    let signals = ShutdownSignals::new()?;
    let mut dev_reload = crate::dev_reload::DevReload::new()?;
    let mut reloading = false;
    // Slot zero owns terminal workflows. Each stacked Workspace menu gets its
    // own tasks and progress channels until it returns to the underlying menu.
    let mut pending: Vec<Option<PendingResume>> = vec![None, None];
    let mut relink_task: Vec<Option<tokio::task::JoinHandle<RelinkResult>>> = vec![None, None];
    let mut folder_task: Vec<Option<tokio::task::JoinHandle<FolderMoveResult>>> = vec![None, None];
    let (mut relink_tx, mut relink_rx): (Vec<_>, Vec<_>) = (0..2)
        .map(|_| tokio::sync::mpsc::unbounded_channel::<String>())
        .unzip();
    let (mut folder_tx, mut folder_rx): (Vec<_>, Vec<_>) = (0..2)
        .map(|_| tokio::sync::mpsc::unbounded_channel::<String>())
        .unzip();
    let mut folder_relocated: Option<(std::path::PathBuf, Option<crate::domain::SessionKey>)> =
        None;
    let launch_dir = std::env::current_dir()?;
    let relocation_state = coordination_state_dir(&browser).map(Path::to_path_buf);
    if let Some(state) = &relocation_state {
        use crate::providers::codex_release::retained;
        let recovery = async {
            if let Some(session) = retained::pending(state)? {
                let target = codex_target(&browser, session)
                    .ok_or("Restore requires the original Codex source.")?;
                tokio::time::timeout(
                    std::time::Duration::from_secs(15),
                    retained::recover(state, &target.source.binary, &target.source.config()),
                )
                .await
                .map_err(|_| "Restoration timed out.")??;
                view.message = Some("Verified saved history after an interrupted Stop.".into());
            }
            Ok::<(), String>(())
        }
        .await;
        if let Err(error) = recovery {
            view.error_dialog = Some(crate::error_dialog::ErrorDialog::information(
                "Check interrupted Stop",
                format!(
                    "{} Check archived sessions in Codex and reopen Tracr to verify restoration.",
                    safe_text(&error)
                ),
            ));
        }
    }
    let mut transcript_capture = relocation_state
        .as_deref()
        .map(crate::capture::Capture::new);
    let recovery = trace.span("ui_recovery_check");
    if let Some((count, folder)) = refresh_recovery(relocation_state.as_deref(), &mut view) {
        if folder {
            view.message = Some(
                "Unfinished folder move. Choose Inspect/recover relocation from Actions.".into(),
            );
        } else if count > 0 {
            view.message = Some(format!(
                "{count} unfinished relocation(s). Choose Inspect/recover relocation from Actions."
            ));
        }
    }
    recovery.finish("ok", None);
    if let Some(state) = &relocation_state {
        match crate::worktree_discard::pending(state) {
            Ok(Some(journal)) => {
                view.discard_recovery_root = Some(journal.root().to_owned());
                view.message = Some(format!(
                    "Unfinished discard. Choose Review unfinished discard from Actions. {}",
                    journal.progress()
                ));
            }
            Ok(None) => {}
            Err(error) => view.message = Some(format!("Cannot inspect discard journal: {error}")),
        }
    }
    let mut git_discovery = crate::git_discovery::Controller::default();
    let mut status_monitor = crate::worktree_status::SharedMonitor::default();
    let mut git_watch = crate::git_watch::Monitor::default();
    let mut next_search_retry = std::time::Instant::now();
    let mut activity_watches = activity::RepositoryWatches::default();
    let mut terminal_git_watch = crate::git_watch::Monitor::default();
    let mut terminal_folder = None;
    let mut git_location = GitLocation::default();
    let mut candidates_dirty = true;
    let mut candidate_context = None;
    let mut discovery_deferred_since = None;
    let mut pointer = mouse::Router::default();
    let mut idle = IdleGate::default();
    idle.wake();
    let mut modal_deadline = std::time::Instant::now();
    let mut folder_checks_dirty = true;
    let (mut first_frame, mut first_rows, mut discovery_frame) = (false, false, false);
    let (mut git_discovery_wait, mut git_preview_wait) = (None, None);
    let outcome: Result<(), Box<dyn std::error::Error>> = async {
        loop {
            workspace_transfer::restore_if_closed(&mut browser, &mut view);
            view.select_dialog_area(view.drawer_open);
            if workspace_modes::poll_resolution(&mut browser, &mut view) {
                idle.wake();
            }
            // A snapshot must never survive discovery, scope, or tree changes.
            view.folder_rows_snapshot = None;
            if view.activity_animation.set_palette(input_reader.activity_palette().map(|mut p| { p.green = p.green.map(|_| [86, 206, 128]); p })) { idle.wake(); }
            let background = input_reader.terminal_background();
            if view.terminal_background != background {
                view.terminal_background = background;
                idle.wake();
            }
            if let Some(notice) = browser.focus_notice.take() { view.message = Some(notice); idle.wake(); }
            // Copy results belong to the surface where the user requested the copy.
            view.select_dialog_area(false);
            if clipboard_copy.as_ref().is_some_and(|(_, task)| task.is_finished()) {
                let (branch, task) = clipboard_copy.take().unwrap();
                view.select_dialog_area(branch);
                view.message = Some(match task.await {
                    Ok(Ok(())) if branch => "Branch name copied".into(),
                    Ok(Ok(())) => "Terminal selection copied".into(),
                    Ok(Err(error)) => error,
                    Err(error) => format!("Copy failed: {error}"),
                });
                view.select_dialog_area(false);
                idle.wake();
            }
            if clipboard_copy.is_none() {
                let request = view.git_branch_copy_request.take().map(|name| (true, name))
                    .or_else(|| view.terminals.borrow_mut().copy_request.take().map(|text| (false, text)));
                if let Some((branch, text)) = request {
                    clipboard_copy = Some((branch, tokio::spawn(crate::clipboard::copy(text))));
                }
            }
            if outer_focused && view.terminals.get_mut().background {
                view.terminals.get_mut().wake_display_poll();
            }
            view.terminals.get_mut().background = !outer_focused;
            let display_notice = host.borrow_mut().take_display_notification();
            if display_notice != DisplayNotice::Idle {
                view.terminals.get_mut().wake_display_poll();
                view.session_preview.get_mut().terminals.wake_display_poll();
            }
            if display_notice == DisplayNotice::Lost {
                view.terminal_updates_degraded = true;
                terminal_host_trace.terminal_host(
                    "terminal_host_notifications_lost",
                    crate::terminal_host::VERSION,
                );
                idle.wake();
            }
            if view.session_preview.borrow_mut().tick(None, &browser) { idle.wake(); }
            let (terminal_changed, terminal_exits) = view.terminals.borrow_mut().poll();
            if let Some(picker) = &mut view.open_sessions && picker.history.focused {
                picker.history.reconcile(&view.terminals.borrow().session_history());
            }
            let swap = view.terminals.get_mut().take_swap();
            let swapped = swap.is_some();
            if let Some(swap) = swap {
                session_navigation::apply_swap(&mut browser, &mut view, *swap);
            }
            let received = view.single_stop.is_none() && workspace_transfer::receive(&mut browser, &mut view);
            if received {
                workspace_modes::receive_context(&mut view);
            }
            if received && view.task_area() == pending.len() {
                pending.push(None);
                relink_task.push(None);
                folder_task.push(None);
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                relink_tx.push(tx);
                relink_rx.push(rx);
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                folder_tx.push(tx);
                folder_rx.push(rx);
            }
            if received || swapped {
                pointer.invalidate(&mut view);
                view.workspace_keyboard.alt_down = 0;
                // Input queued for the outgoing screen must not reach the new
                // terminal or confirm its transferred dialog.
                while input_reader.poll(Duration::ZERO)? {
                    match input_reader.read()?.event {
                        Event::FocusGained => outer_focused = true,
                        Event::FocusLost => outer_focused = false,
                        _ => {}
                    }
                }
                idle.wake();
            }
            view.select_dialog_area(false);
            session_navigation::show_swapped_stop(&mut view);
            candidates_dirty |= view.sync_terminal_folders(&mut browser);
            let stopping_terminal = view.single_stop.as_ref().is_some_and(|(_, stop)| terminal_exits.iter().any(|exit| stop.tracks_terminal(exit.id)));
            let unexpected_terminal_failure = terminal_exits.iter().find(|notice| {
                notice.failed && notice.was_active
                    && !view.single_stop.as_ref().is_some_and(|(_, stop)| stop.tracks_terminal(notice.id))
                    && !view.discard.as_ref().is_some_and(|modal| modal.tracks_terminal(notice.id))
                    && !view.session_release.as_ref().is_some_and(|modal| modal.tracks_terminal(notice.id))
            });
            if let Some(modal) = view.discard.as_mut() {
                if modal.poll_terminals(&view.terminals.borrow(), &terminal_exits, std::time::Instant::now()) {
                    idle.wake();
                }
            }
            if let Some(modal) = view.session_release.as_mut() {
                modal.poll_terminals(&mut view.terminals.borrow_mut(), &terminal_exits);
            }
            if terminal_changed { idle.wake(); }
            if let Some(error)=view.terminals.borrow_mut().input_error.take() {view.message=Some(error); idle.wake();}
            if !terminal_exits.is_empty() {
                for notice in &terminal_exits {
                    view.transcript_drafts.remove(notice.id);
                }
                if view.terminals.borrow().active.is_none() && !view.drawer_open && (!stopping_terminal || view.open_sessions.is_none()) { view.show_workspace_tab(0); }
                view.message = Some(terminal_exits.iter().map(|notice| notice.message.as_str()).collect::<Vec<_>>().join("; "));
                if let Some(notice) = unexpected_terminal_failure {
                    view.error_dialog = Some(crate::error_dialog::ErrorDialog::new("Session exited", "The session remains available to resume.", notice.message.clone()));
                }
                browser.invalidate_git();
                if !stopping_terminal { discovery.refresh(&mut browser); }
            }
            if view.expire_stop_rows(&browser, std::time::Instant::now()) {
                idle.wake();
            }
            if let Some((_, stop)) = &mut view.single_stop
                && stop.poll(view.terminals.get_mut(), &terminal_exits) {
                for update in stop.updates() { view.stop_rows.update(update); }
                idle.wake();
            }
            if view.single_stop.as_ref().is_some_and(|(_, stop)| stop.finished()) {
                let (owner, mut stop) = view.single_stop.take().expect("finished stop");
                let outcome = stop.result().await;
                for update in stop.updates() { view.stop_rows.update(update); }
                match outcome {
                    Ok(crate::session_release_ui::SingleOutcome::Stopped(keys)) => {
                        view.stop_rows.clear_progress();
                        view.stop_rows.update((stop.session.clone(), StopStatus::Stopped));
                        discovery.refresh_after_stop(&mut browser, &keys);
                    }
                    Ok(crate::session_release_ui::SingleOutcome::Partial { released, still_loaded, detail }) => {
                        // Never replace a verified parent with its child's failure.
                        view.stop_rows.fail_pending(&safe_text(&detail));
                        if still_loaded > 0 {
                            view.stop_notice = Some((format!("{} stopped, {still_loaded} unresolved. Select a session and press i for details.", released.len()), None));
                        }
                        if !released.is_empty() { discovery.refresh_after_stop(&mut browser, &released); }
                    }
                    Ok(crate::session_release_ui::SingleOutcome::Review(state, target, plan)) => {
                        view.stop_rows.clear_progress();
                        view.select_dialog_area(owner);
                        view.session_release = Some(crate::session_release_ui::Modal::group_review(state, *target, plan));
                    }
                    Err(reason) => {
                        let reason = safe_text(&reason);
                        view.stop_rows.fail_pending(&reason);
                        if !stop.released.is_empty() { discovery.refresh_after_stop(&mut browser, &stop.released); }
                    }
                }
                idle.wake();
            }
            view.select_dialog_area(view.drawer_open);
            if input_monitor.poll(&mut browser, view.open_sessions.is_some()).await { idle.wake(); }
            let mut session_metadata_changed = false;
            let mut pending_selection = None;
            for _ in 0..100 {
                match discovery.rx.try_recv() {
                    Ok(update) => {
                        let timing = trace.enabled().then(|| {
                            let (stage, source, count) = update.trace_details();
                            let span = match source {
                                Some(source) => trace.for_source(source).span(stage),
                                None => trace.span(stage),
                            };
                            (span, count)
                        });
                        if browser.update_changes(&update) {
                            let paths_changed = matches!(&update, crate::browser::Update::Page { .. } | crate::browser::Update::Finished { .. } | crate::browser::Update::Live { .. } | crate::browser::Update::StandaloneLive { .. });
                            session_metadata_changed |= paths_changed;
                            candidates_dirty |= paths_changed; folder_checks_dirty |= paths_changed;
                            let live = matches!(&update, crate::browser::Update::Live { .. } | crate::browser::Update::StandaloneLive { .. });
                            browser.apply_deferred(update, &mut pending_selection);
                            if live { browser.finish_updates(&mut pending_selection); }
                            idle.wake();
                            if live && let Err(error) = completions.observe(browser.observed_statuses(), view.visible_conversation(&browser, outer_focused).as_ref()) {
                                view.message = Some(format!("Session completion history: {error}"));
                            }
                            if let Some((span, count)) = timing { span.finish("ok", count); }
                        } else if let Some((span, count)) = timing {
                            span.finish("unchanged", count);
                        }
                    }
                    Err(_) => break,
                }
            }
            browser.finish_updates(&mut pending_selection);
            let context_changed = view.terminals.get_mut().tick_titles(&browser).await;
            if terminal_changed || context_changed || session_metadata_changed {
                let hosted = view.terminals.get_mut().hosted_sessions(&browser);
                let changed = browser.set_hosted_sessions(hosted);
                if changed && let Err(error) = completions.observe(browser.observed_statuses(), view.visible_conversation(&browser, outer_focused).as_ref()) {
                    view.message = Some(format!("Session completion history: {error}"));
                }
                if changed || context_changed {
                    idle.wake();
                }
            }
            match completions.refresh(&mut browser.unseen_completions) {
                Ok(true) => { browser.invalidate_views(); idle.wake(); }
                Ok(false) => (),
                Err(error) => { view.message = Some(format!("Session completion history: {error}")); }
            }
            if let Some(capture) = &mut transcript_capture
                && let Some(notice) = capture.tick(&browser, view.terminals.get_mut()).await
            {
                view.message.get_or_insert(notice);
                idle.wake();
            }
            if prompt.poll(&browser).await { idle.wake(); }
            if view.checkout_preview.needs_poll() {
                let review_captures_input = view.review_captures_input();
                let preview_feedback_visible = outer_focused && view.terminal_focused();
                if view.checkout_preview.update(preview_feedback_visible).await {
                    idle.wake();
                }
                if view.checkout_preview.poll_review(&browser).await {
                    idle.wake();
                }
                // Drop input queued during review or cleanup before exposing the agent
                // terminal again, but keep focus reports for the completion hint.
                if review_captures_input && !view.review_captures_input() {
                    view.workspace_keyboard.alt_down = 0;
                    while input_reader.poll(Duration::ZERO)? {
                        match input_reader.read()?.event {
                            Event::FocusGained => outer_focused = true,
                            Event::FocusLost => outer_focused = false,
                            _ => {}
                        }
                    }
                }
            }
            if view.sync_reviews(&mut browser) {
                idle.wake();
            }
            let search_active = (view.editing || view.workspace_search_visible()) && browser.deep_search && !view.search_query.trim().is_empty();
            let search_folder = workspace_folder(&browser, &view);
            let search_group = browser.folder.clone();
            let scope = if view.workspace_search_visible() { workspace_search_scope(&view, &search_group, search_folder.as_deref()) } else { crate::search::Scope::BrowserFocus };
            if content_search.tick_scoped(&mut browser, search_active, scope) {
                if view.editing && view.search_selected.is_none() {
                    view.search_selected = search_rows(&browser, &view).first().map(|s| s.key.clone());
                }
                idle.wake();
            }
            let status_tick = trace.span("ui_worktree_status_poll");
            if status_monitor.tick(&mut browser).await {
                browser.invalidate_views();
                idle.wake();
            }
            status_tick.finish("ok", None);
            let now = std::time::Instant::now();
            let active_folder = view.terminals.borrow().active_context_folder(&browser).map(Path::to_owned);
            if terminal_folder != active_folder {
                terminal_folder = active_folder;
                candidates_dirty = true;
                idle.wake();
            }
            let terminal_repository = terminal_folder.as_ref().and_then(|folder| browser.ownership.get(folder)).and_then(|record| record.effective()).and_then(|outcome| match outcome {
                crate::git_discovery::Outcome::Repository { repository, .. } => Some(repository.common_dir.clone()),
                _ => None,
            });
            let watch_poll = trace.span("ui_git_watch_poll");
            terminal_git_watch.context(terminal_repository.filter(|id| git_watch.repository() != Some(id)), browser.git_generation, terminal_folder.is_some());
            let folders_visible = view.drawer_open && view.context() == 0 && !view.folders_hidden && !view.project_filter.active();
            activity_watches.update(&browser, view.open_sessions.is_some(), folders_visible, view.search_repositories.get_mut(), [git_watch.repository(), terminal_git_watch.repository()]);
            // If the OS cannot subscribe (for example, inotify limits), keep just the
            // repositories on the visible Search page current via background discovery.
            if now >= next_search_retry && !git_discovery.pending() {
                next_search_retry = now + Duration::from_secs(5);
                for watcher in [&git_watch, &terminal_git_watch].into_iter().chain(activity_watches.monitors.values()) {
                    if watcher.error.is_some() && let Some(id) = watcher.repository()
                        && view.search_repositories.get_mut().contains(id)
                    {
                        git_discovery.refresh_repository(id, false);
                    }
                }
            }
            for watcher in [&mut git_watch, &mut terminal_git_watch].into_iter().chain(activity_watches.monitors.values_mut()) {
                if let Some(change) = watcher.poll(now, git_discovery.pending() || view.history.loading()) {
                    watcher.reconcile();
                    if let Some(id) = watcher.repository() {
                        git_discovery.refresh_repository(id, change == crate::git_watch::Change::Topology);
                        let retry_paths = browser.invalidate_git_repository(id, change == crate::git_watch::Change::Topology);
                        git_discovery.forget(&retry_paths);
                        view.history.request_refresh();
                        idle.wake();
                    }
                }
            }
            watch_poll.finish("ok", None);
            if view.git_watch_error != git_watch.error { view.git_watch_error = git_watch.error.clone(); idle.wake(); }
            let copy_ready = view.error_dialog.as_ref().is_some_and(|dialog| dialog.copy_task.as_ref().is_some_and(|task| task.is_finished())) || view.info.as_ref().is_some_and(|info| info.dialog.copy_task.as_ref().is_some_and(|task| task.is_finished()));
            let picker_ready = view.creation_destination.as_ref().is_some_and(|destination| destination.picker.needs_tick()) || view.relink.as_ref().is_some_and(|modal| modal.picker.as_ref().is_some_and(|picker| picker.needs_tick()));
            let modal_timer = view.folder_move.is_some() && now >= modal_deadline;
            if modal_timer { modal_deadline = now + Duration::from_millis(100); }
            let resized = signals.resize.swap(false, std::sync::atomic::Ordering::Relaxed);
            if resized { pointer.invalidate(&mut view); }
            let reload_requested = dev_reload.requested();
            let input_waiting = view.folder_navigation.pending() && view.focus == 0 && !view.git_focus && input_reader.poll(Duration::ZERO)?;
            let discovery_ready = candidates_dirty || git_discovery.needs_poll();
            // Let the pending input or its redraw run first, with a time bound
            // so a continuously busy terminal cannot starve discovery.
            let prioritize_input = discovery_ready
                && (terminal_changed || idle.dirty || (!view.terminals.borrow().input_backlogged()
                    && input_reader.poll(Duration::ZERO)?))
                && now.duration_since(*discovery_deferred_since.get_or_insert(now)) < Duration::from_millis(16);
            if !prioritize_input {
                discovery_deferred_since = None;
            }
            let defer_git = prioritize_input || (view.folder_navigation.pending() && !view.folder_navigation.ready(now, input_waiting));
            let hidden_busy = view.hidden_dialogs.worktree_create.is_some() || view.hidden_dialogs.folder_move.is_some()
                || view.hidden_dialogs.relink.is_some() || view.hidden_dialogs.commit_info.is_some()
                || view.hidden_dialogs.preparing || view.hidden_dialogs.error_dialog.as_ref().is_some_and(|d| d.copy_task.is_some())
                || view.hidden_dialogs.info.as_ref().is_some_and(|i| i.dialog.copy_task.is_some());
            let hidden_tick = hidden_busy && now >= modal_deadline;
            if hidden_tick { modal_deadline = now + Duration::from_millis(100); }
            let activity = view.session_release.as_ref().is_some_and(|modal| modal.ready()) || view.discard.as_ref().is_some_and(|modal| modal.ready()) || view.folder_navigation.ready(now, input_waiting) || hidden_tick || view.commit_info.as_ref().is_some_and(|info| info.ready()) || view.git_details.as_ref().is_some_and(|info| info.ready()) || view.working_changes.as_ref().is_some_and(|pane| pane.ready(&browser)) || reload_requested || view.worktree_create.as_ref().is_some_and(|modal| modal.ready()) || resized || (!defer_git && (candidates_dirty || git_discovery.needs_poll() || view.history.needs_poll())) || copy_ready || picker_ready || modal_timer
                || view.working_changes_dialog.as_ref().is_some_and(|changes| changes.ready(&browser))
                || pending[view.task_area()].as_ref().is_some_and(|p| p.task.is_finished())
                || relink_task[view.task_area()].as_ref().is_some_and(|task| task.is_finished()) || folder_task[view.task_area()].as_ref().is_some_and(|task| task.is_finished())
                || !relink_rx[view.task_area()].is_empty() || !folder_rx[view.task_area()].is_empty()
                || signals.terminate.load(std::sync::atomic::Ordering::Relaxed) || signals.interrupt.load(std::sync::atomic::Ordering::Relaxed);
            if idle.ready(now, activity) {
            if !defer_git {
            let git_poll = trace.span("ui_git_discovery_poll");
            git_discovery.generation(browser.git_generation);
            let context_changed = candidate_context.as_ref().is_none_or(|(generation, folder, expanded, archived)| *generation != browser.git_generation || folder != &browser.folder || expanded != &browser.expanded || *archived != browser.include_archived);
            if candidates_dirty || context_changed {
                let mut candidates = Vec::new();
                candidates.extend(terminal_folder.iter().cloned());
                if let FolderFilter::Path(path) = &browser.folder { candidates.push(path.clone()); }
                candidates.extend(browser.folder_tree().iter().filter_map(|r| match &r.filter { FolderFilter::Path(p) => Some(p.clone()), _ => None }));
                candidates.extend(browser.terminal_folders().cloned());
                if let Some(workspace) = &view.workspace.active {
                    candidates.push(workspace.selected_path.clone());
                }
                candidates.extend(browser.catalog().iter().filter_map(|s| s.cwd.clone()));
                candidates.extend(browser.unsaved_live_sessions().filter_map(|s| s.cwd.clone()));
                candidates.extend(browser.repositories.values().flat_map(|r| r.worktrees.iter().map(|w| w.path.clone())));
                git_discovery.set_candidates(candidates);
                candidate_context = Some((browser.git_generation, browser.folder.clone(), browser.expanded.clone(), browser.include_archived));
                candidates_dirty = false;
            }
            let updates = git_discovery.poll().await;
            let git_update_count = updates.len();
            candidates_dirty |= git_discovery.apply_batch(&mut browser, updates);
            git_poll.finish("ok", Some(git_update_count));
            if trace.enabled() {
                track_startup_wait(&trace, &mut git_discovery_wait, "git_discovery_wait", git_discovery.pending());
            }
            let git_preview = trace.span("ui_git_preview_poll");
            let target = view.workspace.active.as_ref().and_then(crate::workspace::Workspace::common_dir).map(Path::to_owned);
            git_location.sync(&browser, &mut view, terminal_folder.as_deref()).await;
            let size = terminal.size()?;
            let area = Rect::new(0, 0, size.width, size.height);
            view.layout_mode.set(LayoutMode::for_size(size.width, size.height));
            let panels = panel_layout(
                workspace_content(area),
                size.height,
                &view,
                &browser,
                target.is_some(),
            );
            let history_area = panels.git_history_area();
            view.git_size_limited = history_area.is_none();
            let page = usize::from(history_area.map_or(0, |area| area.height.saturating_sub(1))).max(1);
            git_watch.context(target.clone(), browser.git_generation, history_area.is_some());
            if target.is_none() {
                view.git_navigation_loading = false;
                view.git_navigation_error = false;
            }
            view.history.tick(target, browser.git_generation, history_area.is_some(), page).await;
            finish_git_navigation(&mut view);
            if let Some(repository) = view.history.repository().filter(|_| !view.history.rows.is_empty()) {
                browser.order_worktrees(repository, view.history.revision(), view.history.rows.iter().filter_map(|row| row.oid.as_deref()));
            }
            let displayed_repository = view.history.repository();
            view.history.set_worktrees(displayed_repository.as_ref().and_then(|id| browser.repositories.get(id)), &browser);
            view.history.set_status(displayed_repository.as_ref().and_then(|id| browser.repositories.get(id)), &browser.worktree_status);
            view.normalize_focus();
            {
                let mut presentation = view.git_sessions.borrow_mut();
                presentation.sync_with_retained(&browser, &view.history, view.stop_rows.sessions());
                let in_history = view.drawer_open && view.git_focus && !view.git_details_focused
                    && !view.modal_open() && history_area.is_some();
                presentation.continue_merge_jump(&mut view.history, in_history);
                presentation.sync_history_anchor(&mut view.history);
                if let Some(key) = &view.transferred_workspace.git_row
                    && presentation.select_key(key, &mut view.history) {
                    view.transferred_workspace.git_row = None;
                }
            }
            view.folder_navigation.finish();
            git_preview.finish("ok", None);
            if trace.enabled() {
                track_startup_wait(&trace, &mut git_preview_wait, "git_preview_wait", view.history.loading() || git_preview_pending(&browser, &view));
            }
            }
            if (signals.terminate.load(std::sync::atomic::Ordering::Relaxed)
                || signals.interrupt.load(std::sync::atomic::Ordering::Relaxed))
                && view.transferred_workspace.depth() > 0
                && pending[view.task_area()].is_none()
                && folder_task[view.task_area()].is_none() && relink_task[view.task_area()].is_none()
                && view.single_stop.is_none() && !view.session_release.as_ref().is_some_and(|m| m.executing())
                && !view.discard.as_ref().is_some_and(|m| m.executing())
                && !view.worktree_create.as_ref().is_some_and(|m| m.executing) {
                view.drawer_open = false;
                view.select_dialog_area(false);
                workspace_transfer::restore_if_closed(&mut browser, &mut view);
                continue;
            }
            // Finish the bounded operation and archive restoration before exiting.
            if (signals.terminate.load(std::sync::atomic::Ordering::Relaxed)
                || signals.interrupt.load(std::sync::atomic::Ordering::Relaxed)) && relink_task.iter().all(Option::is_none) && folder_task.iter().all(Option::is_none) && view.single_stop.is_none() && !view.session_release.as_ref().is_some_and(|modal| modal.executing()) && !view.discard.as_ref().is_some_and(|modal| modal.executing()) && !view.worktree_create.as_ref().is_some_and(|modal| modal.executing) && !view.hidden_dialogs.worktree_create.as_ref().is_some_and(|modal| modal.executing) {
                break;
            }
            // Reload is distinct from termination: never interrupt interactive Codex.
            // This window's known terminals and mutations must also settle first.
            if reload_requested && !view.terminals.borrow().has_known_terminals() && relink_task.iter().all(Option::is_none) && folder_task.iter().all(Option::is_none)
                && view.single_stop.is_none() && !view.session_release.as_ref().is_some_and(|modal| modal.executing())
                && !view.discard.as_ref().is_some_and(|modal| modal.executing())
                && !view.worktree_create.as_ref().is_some_and(|modal| modal.executing) && !view.hidden_dialogs.worktree_create.as_ref().is_some_and(|modal| modal.executing) {
                reloading = true;
                break;
            }
            if let Some(modal) = view.session_release.as_mut().filter(|modal| modal.ready())
                && modal.tick(&view.terminals).await
            {
                while input_reader.poll(Duration::ZERO)? { let _ = input_reader.read()?; }
            }
            if let Some(modal) = view.discard.as_mut().filter(|modal| modal.ready()) {
                while input_reader.poll(Duration::ZERO)? { let _ = input_reader.read()?; }
                let session = modal.session_key().is_some();
                let refreshing_archive = modal.archive_attempt_ready();
                let applying = modal.applying();
                let result = modal.tick().await;
                if applying && !modal.applying() {
                    view.terminals.borrow().release();
                }
                if let Some(result) = result {
                    use crate::worktree_discard_ui::Discarded;

                    view.discard = None;
                    match result {
                        Ok(Discarded::Archived(key)) => {
                            browser.mark_session_archived(&key);
                            if !browser.include_archived && view.search_selected.as_ref() == Some(&key) {
                                view.search_selected = None;
                            }
                            view.message = Some("Codex session archived.".into());
                        }
                        Ok(Discarded::Session(key)) => {
                            browser.remove_session(&key);
                            if view.search_selected.as_ref() == Some(&key) {
                                view.search_selected = None;
                            }
                            view.message = Some("Codex session deleted.".into());
                        }
                        Ok(Discarded::Worktree(main)) => {
                            if browser.focus_root.is_some() { browser.focus_root = Some(main.clone()); }
                            browser.open_folder(main);
                            view.focus = 0;
                            view.git_focus = false;
                            view.discard_recovery_root = None;
                            view.message = Some("Worktree, local branch, and conversations discarded.".into());
                        }
                        Err(error) if session => {
                            view.error_dialog = Some(crate::error_dialog::ErrorDialog::new(
                                "Session deletion stopped", "Refreshing the session list.", error,
                            ));
                        }
                        Err(error) => {
                            let pending = relocation_state.as_deref().map(crate::worktree_discard::pending).transpose();
                            let progress = match pending {
                                Ok(Some(Some(journal))) => {
                                    view.discard_recovery_root = Some(journal.root().to_owned());
                                    format!("{} Choose Review unfinished discard from Actions for remaining cleanup.", journal.progress())
                                }
                                Ok(_) => {
                                    view.discard_recovery_root = None;
                                    String::new()
                                }
                                Err(error) => format!("Cannot read discard progress: {error}"),
                            };
                            view.error_dialog = Some(crate::error_dialog::ErrorDialog::new(
                                "Discard stopped", "Review the reported state before retrying.", format!("{error}\n{progress}"),
                            ));
                        }
                    }
                    if !session {
                        browser.invalidate_git();
                        view.history.request_refresh();
                        candidates_dirty = true;
                    }
                    discovery.refresh(&mut browser);
                } else if let Some(root) = modal.recovery_root() {
                    view.discard_recovery_root = Some(root.to_owned());
                } else if refreshing_archive {
                    discovery.refresh(&mut browser);
                }
            }
            // Hidden forms continue polling; their results stay with their owner.
            for owner in [false, true] {
            view.select_dialog_area(owner);
            let worktree_ready = view.worktree_create.as_ref().is_some_and(|modal| modal.ready());
            let worktree_result = if let Some(modal) = view.worktree_create.as_mut() { modal.tick().await } else { None };
            if worktree_ready {
                // Discard queued input after worktree checks or creation complete.
                while view.dialog_area == view.drawer_open && input_reader.poll(Duration::ZERO)? { let _ = input_reader.read()?; }
            }
            if let Some(result) = worktree_result {
                browser.invalidate_git();
                candidates_dirty = true;
                match result {
                    Ok(path) => {
                        browser.open_folder(path.clone());
                        let source = view.worktree_create.take().and_then(|form| form.session_source);
                        view.git_focus = false;
                        view.focus = 0;
                        view.folders_hidden = false;
                        if let Some(source) = source {
                            launch_worktree_session(&browser, &mut view, path, source, retry_terminal_host(), transcript_capture.as_mut()).await;
                        }
                        discovery.refresh(&mut browser);
                    }
                    Err(error) => view.error_dialog = Some(crate::error_dialog::ErrorDialog::new("Couldn't create worktree", "Inspect creation state before retrying", error)),
                }
            }
            while let Ok(message)=relink_rx[view.task_area()].try_recv() {
                if let Some(dialog)=view.terminal_recovery.as_mut(){dialog.progress=message.clone();}
                if let Some(modal)=view.relink.as_mut(){modal.error=Some(message);}
            }
            while let Ok(message)=folder_rx[view.task_area()].try_recv() {
                if let Some(modal)=view.folder_move.as_mut(){modal.message=Some(message);}
            }
            if let Some(modal)=view.folder_move.as_mut(){modal.tick();}
            if folder_task[view.task_area()].as_ref().is_some_and(|t|t.is_finished()) {
                let result=folder_task[view.task_area()].take().expect("finished folder move").await;
                while view.dialog_area == view.drawer_open && input_reader.poll(Duration::ZERO)?{let _=input_reader.read()?;}
                match result {
                    Ok(FolderMoveResult::Preview(Ok(plan)))=>{
                        if let Some(modal)=view.folder_move.as_mut(){modal.busy=false;modal.message=None;modal.plan=Some(plan);}
                    },
                    Ok(FolderMoveResult::Applied(crate::folder_move::Outcome::Complete(plan)))=>{
                        let mut destination = plan.target.clone();
                        if let Some(relative) = browser.focus_root.as_deref()
                            .and_then(|root| root.strip_prefix(&plan.old).ok())
                        {
                            if !relative.as_os_str().is_empty() {
                                destination = plan.target.join(relative);
                            }
                            browser.focus_root = Some(destination.clone());
                        }
                        folder_relocated = Some((destination.clone(), browser.selected.clone()));
                        browser.open_folder(destination);view.folder_move=None;view.focus=0;
                        view.message=Some("Folder and sessions moved and verified.".into());browser.invalidate_git(); discovery.refresh(&mut browser);
                    },
                    other=>{
                        let (message,recovery)=match other {
                            Ok(FolderMoveResult::Preview(Err(e)))=>(e,false),
                            Ok(FolderMoveResult::Applied(crate::folder_move::Outcome::Failed{message,recovery}))=>(message,recovery),
                            Err(e)=>(format!("Folder move stopped: {e}"),true),
                            _=>unreachable!(),
                        };
                        show_folder_failure(&mut view,message,recovery);
                        browser.invalidate_git(); discovery.refresh(&mut browser);
                    }
                }
                refresh_recovery(relocation_state.as_deref(), &mut view);
            }
            if let Some(info)=view.commit_info.as_mut(){info.tick().await;}
            if let Some(changes) = view.working_changes_dialog.as_mut() { changes.tick(&browser).await; }
            if let Some(dialog)=view.error_dialog.as_mut(){dialog.tick().await;}
            if let Some(info)=view.info.as_mut(){info.refresh_with_stop(&browser, &view.stop_rows);info.dialog.tick().await;}
            if relink_task[view.task_area()].as_ref().is_some_and(|t|t.is_finished()) {
                let task=relink_task[view.task_area()].take().expect("finished relocation");
                while view.dialog_area == view.drawer_open && input_reader.poll(Duration::ZERO)?{let _=input_reader.read()?;}
                match task.await {
                    Ok(RelinkResult::Forked(result)) => {
                        view.relink = None;
                        match result {
                            Ok(session) => {
                                let folder = session.cwd.expect("verified fork directory");
                                view.git_focus = false;
                                view.focus = 1;
                                browser.open_folder(folder.clone());
                                browser.selected = Some(session.key.clone());
                                folder_relocated = Some((folder, Some(session.key)));
                                view.message = Some("Fork created in the selected checkout.".into());
                            }
                            Err(error) => {
                                view.error_dialog = Some(crate::error_dialog::ErrorDialog::information(
                                    "Could not verify fork", safe_text(&error),
                                ));
                            }
                        }
                        discovery.refresh(&mut browser);
                    }
                    Ok(RelinkResult::Terminals(result)) => {
                        let failure = match result {
                            Ok(commands) => crate::providers::codex_terminals::Blocker::Commands(commands).failure(),
                            Err(error) => error,
                        };
                        show_relink_failure(&mut view,failure,false);
                    }
                    Ok(RelinkResult::DestinationError(error)) => {
                        if let Some(modal) = view.relink.as_mut() { modal.busy = false; modal.executing = false; modal.error = Some(error); }
                    }
                    Ok(RelinkResult::ChooseDestination) => {
                        if let Some(modal) = view.relink.as_mut() { modal.busy=false; }
                    }
                    Ok(RelinkResult::Standalone(review)) => {
                        if let Some(modal) = view.relink.as_mut() {
                            modal.busy = false;
                            modal.input = review.target().display().to_string();
                            modal.standalone = Some(review);
                            view.relink_back = true;
                            view.relink_scroll = 0;
                        }
                    }
                    Ok(RelinkResult::Preview(result))=>match result {
                        Ok(p)=>if let Some(modal)=view.relink.as_mut(){modal.busy=false;modal.executing=false;if p.selected_has_parent(){modal.picker=None;}modal.family=Some(p);view.relink_back=false;view.relink_scroll=0;},
                        Err(e)=>{
                            let recovering=view.relink.as_ref().is_some_and(|m|m.recovery);
                            show_relink_failure(&mut view,e,recovering);
                        },
                    },
                    Ok(RelinkResult::FamilyApplied(result)) => match result {
                        Ok(processes) => {
                            if let Some(modal) = view.relink.take() {
                                view.report_relinked(&modal.session.key, &modal.destination(), processes);
                            }
                            browser.invalidate_git();
                            discovery.refresh(&mut browser);
                        }
                        Err(error) => {
                            let pending=relocation_state.as_deref().is_some_and(|s|crate::family_relink::pending(s).map_or(true,|p|!p.is_empty()));
                            show_relink_failure(&mut view,error.into(),pending);
                            browser.invalidate_git();
                            discovery.refresh(&mut browser);
                        }
                    },
                    Ok(RelinkResult::Applied(crate::relocation::Outcome::Verified(p)))=>{
                        view.terminal_recovery = None;
                        view.relink = None;
                        view.report_relinked(&p.key, &p.target, Default::default());
                        browser.invalidate_git();
                        discovery.refresh(&mut browser);
                    },
                    Ok(RelinkResult::Applied(crate::relocation::Outcome::Rejected(e)))=>{
                        show_relink_failure(&mut view,e,false);browser.invalidate_git(); discovery.refresh(&mut browser);
                    },
                    Ok(RelinkResult::Applied(crate::relocation::Outcome::Unresolved(e)))=>{
                        show_relink_failure(&mut view,e,true);browser.invalidate_git(); discovery.refresh(&mut browser);
                    },
                    Err(e)=>{show_relink_failure(&mut view,format!("Relocation stopped: {e}").into(),true);}
                }
                refresh_recovery(relocation_state.as_deref(), &mut view);
            }
            if let Some(workspace) = &view.workspace.active {
                last_folder = Some(workspace.selected_path.clone());
            }
            if !browser.loading() {
                if let Some((path,selected))=folder_relocated.take(){
                    browser.open_folder(path);
                    if selected.as_ref().is_some_and(|k|browser.visible().iter().any(|s|&s.key==k)){browser.selected=selected;}
                }
            }
            if let Some(destination) = &mut view.creation_destination {
                destination.picker.tick(&mut destination.input);
            }
            if let Some(modal)=view.relink.as_mut(){
                if !modal.busy && !modal.reviewing(){if let Some(picker)=modal.picker.as_mut(){if modal.error.is_none() { picker.refresh_session_inventory(&browser); } picker.tick(&mut modal.input);}}
            }
            if let Some(modal)=view.folder_move.as_mut(){ modal.monitor(&browser); }
            if folder_checks_dirty || browser.loading() {
                let checks = trace.span("ui_schedule_folder_checks");
                discovery.check_folders(&browser);
                folder_checks_dirty = false;
                checks.finish("ok", None);
            }
            if pending.iter().all(Option::is_none) && relink_task.iter().all(Option::is_none) {
                if let Some(info) = &view.info {
                    discovery.detail_for(&browser, &info.session.key);
                } else {
                    discovery.detail(&browser);
                }
            }
            if pending[view.task_area()].as_ref().is_some_and(|p| p.task.is_finished()) {
                let mut ready = pending[view.task_area()].take().expect("finished preparation");
                view.preparing = false;
                // An Enter queued during preparation must not approve a changed folder.
                while view.dialog_area == view.drawer_open && input_reader.poll(Duration::ZERO)? {
                    let _ = input_reader.read()?;
                }
                match (&mut ready.task).await {
                    Ok(Ok(command)) => {
                        browser.details.insert(
                            command.session.key.clone(),
                            Ok(Some(command.session.clone())),
                        );
                        if ready.observed_cwd.as_ref() != Some(&command.cwd) {
                            view.focus = 1;
                            let mut info = InfoModal::new(&browser, command.session.clone());
                            info.dialog.title = "Session folder changed".into();
                            info.warning = Some(format!("Previously displayed folder: {}\nCurrent resume folder: {}\n\nResume was stopped. Close this dialog, then press Enter in Search to request resume in the updated folder. The destination will be checked again.", ready.observed_cwd.as_ref().map(|p|p.display().to_string()).unwrap_or_else(||"Unknown".into()), command.cwd.display()));
                            info.refresh(&browser);
                            view.info = Some(info);
                            view.message = Some(format!(
                                "Resume folder changed to {}. Review it, then press Enter again.",
                                command.cwd.display()
                            ));
                        } else {
                            use session_navigation::OpenOutcome;
                            let key = &command.session.key;
                            let mut capture_observation = None;
                            let result = match session_navigation::reuse(&mut browser, &mut view, key) {
                                Some(outcome) => Ok(outcome),
                                None => {
                                    save_folder(&mut browser, last_folder.as_deref(), &mut view);
                                    capture_observation = Some(crate::capture::Observation::now());
                                    session_navigation::launch(
                                        &mut browser, &mut view, &command.launch, Some(key.clone()),
                                        command.session.title.clone(), false,
                                    )
                                }
                            };
                            match result {
                                Ok(OpenOutcome::Opened) => {
                                    if let (Some(capture), Some(observation)) = (&mut transcript_capture, capture_observation) {
                                        capture.observe(key.clone(), command.cwd.clone(), observation);
                                    }
                                    if browser.folder == ready.origin {
                                        open_session_folder(&mut browser, &command.cwd);
                                    }
                                    let active = view.terminals.borrow().active;
                                    if active.is_some() {
                                        session_navigation::open_local(&mut browser, &mut view);
                                    }
                                    browser.selected = Some(key.clone());
                                    candidates_dirty |= view.sync_terminal_folders(&mut browser);
                                }
                                Ok(OpenOutcome::Jumped | OpenOutcome::Failed) => (),
                                Err(error) => view.message = Some(format!("Could not resume Codex: {error}")),
                            }
                        }
                    }
                    Ok(Err(error)) => view.message = Some(error),
                    Err(error) => {
                        view.message = Some(format!("Resume preparation failed: {error}"))
                    }
                }
            }
            }
            view.select_dialog_area(view.drawer_open);
            view.normalize_focus();

            let size = terminal.size()?;
            let panels = panel_layout(
                workspace_content(Rect::new(0, 0, size.width, size.height)),
                size.height,
                &view,
                &browser,
                selected_git_repository(&browser).is_some(),
            );
            view.apply_git_layout(&panels);
            sync_git_details(&browser, &mut view);
            if let Some(info) = view.git_details.as_mut() { info.tick().await; }
            if let Some(pane) = view.working_changes.as_mut() { pane.tick(&browser).await; }
            let frame_timing = trace.span("ui_draw_frame");
            let folder_rows = view.folder_rows(&browser);
            reconcile_subagent_selection(&mut browser, &mut view, &folder_rows);
            if view.folder_navigation.return_from_sessions.as_ref().is_some_and(
                |(session_folder, _)| !matches!(&browser.folder, FolderFilter::Path(path) if path == session_folder),
            ) {
                view.folder_navigation.return_from_sessions = None;
            }
            view.folder_rows_snapshot = Some(folder_rows);
            view.session_rows_drawn.set(false);
            view.search_age_deadline.set(None);
            view.search_repositories.get_mut().clear();
            if let Some(picker) = &view.open_sessions {
                picker.age_deadline.set(None);
            }
            if let Err(error) = completions.watch(view.visible_conversation(&browser, outer_focused).as_ref()) {
                view.message = Some(format!("Session completion history: {error}"));
            }
            prompt.sync(if outer_focused { view.finished_prompt(&browser) } else { None });
            let mut animation_deadline = None;
            let mut hits = mouse::HitMap::default();
            terminal.draw(|frame| {
                draw_frame_with_prompt(frame, &browser, &view, &mut hits, &prompt);
                animation_deadline = view.activity_animation.finish(frame, std::time::Instant::now()).filter(|_| outer_focused);
            })?;
            if crate::inline_terminal::kitty::supported() {
                let terminals = view.terminals.borrow();
                let images = if prompt.displayed.is_some() || view.drawer_open || view.checkout_modal().is_some() || view.workflow_modal().is_some() {
                    None
                } else {
                    terminals.graphics_view()
                };
                terminal_images.draw(terminal.backend_mut(), Rect::new(0, 0, size.width, size.height), images)?;
            }
            let _ = window_title.update(&browser, &view);
            let displayed = session_navigation::manager_display(&view);
            if host.borrow().online() {
                if let Err(error) = platform_discovery.register_after_draw(view.terminals.get_mut(), displayed, view.drawer_open, &mut window_title) {
                    view.message = Some(error.to_string());
                    idle.wake();
                }
                let stop = session_navigation::displayed_stop(&view, displayed);
                let folder = displayed_folder(&browser, &view, displayed);
                let _ = view.terminals.get_mut().publish_view(displayed, stop, folder.as_deref().map(Into::into));
            }
            pointer.publish(hits, &mut view);
            frame_timing.finish("ok", None);
            if trace.enabled() {
                if !first_frame {
                    trace.mark("ui_first_frame", None);
                    first_frame = true;
                }
                if !first_rows && view.session_rows_drawn.get() {
                    trace.mark("ui_first_session_frame", None);
                    first_rows = true;
                }
                if !discovery_frame && !browser.loading() {
                    let incomplete = browser.diagnostics().iter().filter(|source| !source.complete).count();
                    trace.mark("ui_discovery_complete_frame", Some(incomplete));
                    discovery_frame = true;
                }
                if discovery_frame && git_discovery_wait.is_none() && git_preview_wait.is_none()
                    && !candidates_dirty && !git_discovery.needs_poll() && !view.history.needs_poll()
                {
                    trace.finish();
                    trace = Default::default();
                }
            }
            idle.deadline = next_age_update(&browser, &view, size.height)
                .into_iter().chain(view.drawer_reminder.get().deadline).chain(animation_deadline).chain(view.open_highlight.deadline.get())
                .chain(view.stop_rows.deadline())
                .chain(view.stop_notice.as_ref().and_then(|(_, deadline)| *deadline).filter(|until| *until > std::time::Instant::now()))
                .chain(platform_discovery.retry_deadline().filter(|_| host.borrow().online())).min();
            }
            // Title animation also runs between draws, including when unfocused.
            let _ = window_title.tick(std::time::Instant::now());
            let busy = view.workspace.resolving() || view.session_preview.borrow().active() || clipboard_copy.is_some() || (!view.terminals.borrow().is_empty() && (outer_focused || host.borrow().notification_fd().is_none() || view.terminals.borrow().input_backlogged())) || browser.loading() || git_discovery.pending() || view.history.loading() || pending.iter().any(Option::is_some) || relink_task.iter().any(Option::is_some) || folder_task.iter().any(Option::is_some)
                || view.relink.is_some() || view.folder_move.is_some() || view.worktree_create.is_some() || view.discard.is_some() || view.single_stop.is_some() || view.session_release.is_some()
                || view.error_dialog.as_ref().is_some_and(|dialog| dialog.copy_task.is_some())
                || view.info.as_ref().is_some_and(|info| info.dialog.copy_task.is_some());
            let mut wait = Duration::from_millis(if busy { 40 } else { 250 });
            if let Some(deadline) = window_title.deadline() { wait = wait.min(deadline.saturating_duration_since(std::time::Instant::now())); }
            if let Some(deadline) = idle.deadline { wait = wait.min(deadline.saturating_duration_since(std::time::Instant::now())); }
            if let Some(deadline) = view.folder_navigation.deadline { wait = wait.min(deadline.saturating_duration_since(std::time::Instant::now())); }
            if !git_discovery.pending() && !view.history.loading() {
                for watcher in [&git_watch, &terminal_git_watch].into_iter().chain(activity_watches.monitors.values()) {
                    if let Some(deadline) = watcher.deadline() { wait = wait.min(deadline.saturating_duration_since(std::time::Instant::now())); }
                }
            }
            guard.enhanced(input_reader.enhanced())?;
            let review_captures_input = view.review_captures_input();
            let terminal_focus = prompt.displayed.is_none() && outer_focused && view.terminal_focused()
                && !view.checkout_preview.has_dialog() && !review_captures_input;
            if let Err(error) = view.terminals.borrow_mut().sync_focus(terminal_focus) { view.message = Some(error.to_string()); }
            let backlogged = !review_captures_input && view.terminals.borrow().input_backlogged();
            let notification_fd = host.borrow().notification_fd();
            if backlogged && notification_fd.is_none() {tokio::time::sleep(wait).await;}
            else if input_reader.poll_with_display(wait, notification_fd, !backlogged)? {
                let packet=if view.coalesce_navigation() { input_reader.read_list_navigation(!project_filter::focused(&view) && !view.workspace_search_visible())? } else { input_reader.read()? };
                if matches!(&packet.event, Event::Key(KeyEvent {kind: KeyEventKind::Press, ..}) | Event::Mouse(crossterm::event::MouseEvent {kind: crossterm::event::MouseEventKind::Down(_), ..})) {
                    view.stop_notice = None;
                }
                if view.workspace_modifier_input(&packet.event) {
                    idle.wake();
                    continue;
                }
                let mut incoming = packet.event;
                let mut unnormalized_mode_key = None;
                if let Event::Key(key) = &mut incoming {
                    let normalized = workspace_keyboard::normalize_mode_key(*key, packet.key.as_ref());
                    if packet.key.is_none() && *key != normalized {
                        unnormalized_mode_key = Some(crate::terminal_input::Key::from_event(*key));
                    }
                    *key = normalized;
                }
                if outer_focused && prompt.clicked_run(&incoming) {
                    if let Err(error) = prompt.preview(&browser, &mut view, false, &mut completions) {
                        view.message = Some(format!("Could not mark reply as read: {error}"));
                    }
                    idle.wake();
                    continue;
                }
                match prompt.consume(&incoming, outer_focused, &mut completions) {
                    Ok(false) => {}
                    Ok(true) => { idle.wake(); continue; }
                    Err(error) => {
                        view.message = Some(format!("Could not mark reply as read: {error}"));
                        idle.wake();
                        continue;
                    }
                }
                if prompt.displayed.is_none() && view.continuation_input(&incoming) {
                    idle.wake();
                    continue;
                }
                let mutation_running = view.transferred_workspace.mutation_running() || relink_task.iter().any(Option::is_some) || folder_task.iter().any(Option::is_some)
                    || view.single_stop.is_some() || view.session_release.as_ref().is_some_and(|m| m.executing())
                    || view.discard.as_ref().is_some_and(|m| m.executing())
                    || view.worktree_create.as_ref().is_some_and(|m| m.executing)
                    || view.hidden_dialogs.worktree_create.as_ref().is_some_and(|m| m.executing);
                let action = if let Event::Mouse(mouse) = incoming {
                    let Some(action)=pointer.dispatch(mouse,&mut browser,&mut view) else { continue; };
                    idle.wake();
                    action
                } else {
                    pointer.clear_click();
                    if project_filter::input(&mut browser, &mut view, &incoming) {
                        idle.wake();
                        continue;
                    }
                    if matches!(incoming, Event::Key(key)
                        if !matches!(key.code, KeyCode::Enter | KeyCode::Char(' ' | '?'))
                            && !(view.open_sessions.is_some() && matches!(key.code, KeyCode::Tab | KeyCode::BackTab))
                            && !open_sessions_shortcut(&view, key))
                    {
                        if let Some(surface) = view.list_surface() { view.mouse_scroll.remove(surface); }
                        view.mouse_folder_top = None;
                    }
                    if let Some(editor) = &mut view.binding_editor
                        && matches!(incoming, Event::Key(_) | Event::Paste(_))
                    {
                        idle.wake();
                        if editor.input(&mut view.bindings, incoming) {
                            view.binding_editor = None;
                        }
                        continue;
                    }
                    let mut forward_released_key = false;
                    if let Event::Key(key) = incoming {
                        match view.bindings.translate(&browser, &view, key) {
                            Some(mapped) => incoming = Event::Key(mapped),
                            None if terminal_focus => forward_released_key = true,
                            None => continue,
                        }
                    }
                    idle.wake();
                    if matches!(incoming, Event::FocusLost | Event::Resize(..)) { pointer.invalidate(&mut view); }
                    if matches!(incoming, Event::FocusGained | Event::FocusLost) {
                        outer_focused = matches!(incoming, Event::FocusGained);
                        if view.folder_navigation.pending() { view.folder_navigation.deadline = Some(std::time::Instant::now()); }
                        continue;
                    }
                    if matches!(view.checkout_modal(), Some(Modal::CheckoutSetup))
                        && matches!(incoming, Event::Key(_) | Event::Paste(_))
                    {
                        view.checkout_preview.input(incoming);
                        continue;
                    }
                    if !forward_released_key && let Event::Key(key) = &incoming
                        && view.workspace_mode_key(&mut browser, *key)
                    {
                        continue;
                    }
                    if !forward_released_key && let Event::Key(key) = &incoming
                        && open_sessions_shortcut(&view, *key)
                    {
                        let learned = view.drawer_reminder.get().learned;
                        open_activity(&mut browser, &mut view, *key);
                        if !learned && view.drawer_reminder.get().learned
                            && let Some(path) = browser.state_path.as_deref()
                            && let Err(error) = crate::state::mark_drawer_shortcut_learned(path) {
                            view.message = Some(format!("Could not save shortcut preference: {error}"));
                        }
                        continue;
                    }
                    if review_captures_input && !view.help
                        && !matches!(&incoming, Event::Key(key) if drawer_shortcut(*key))
                    {
                        view.checkout_preview.review_input(incoming);
                        continue;
                    }
                    if !forward_released_key
                        && let Event::Key(key) = &incoming
                        && drawer_shortcut(*key)
                    {
                        handle_mapped_key(&mut browser, &mut view, *key);
                        continue;
                    }
                    if view.terminal_focused() && matches!(&incoming, Event::Key(key) if key.code == KeyCode::Char('b') && key.modifiers == KeyModifiers::CONTROL) {
                        if matches!(&incoming, Event::Key(key) if key.kind == KeyEventKind::Press) {
                            view.select_workspace_mode(&mut browser, 1);
                        }
                        continue;
                    }
                    if prompt.displayed.is_some() && let Event::Key(key) = incoming {
                        if outer_focused && key.kind == KeyEventKind::Press && key.code == KeyCode::F(5)
                            && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
                            && let Err(error) = prompt.preview(&browser, &mut view, key.modifiers == KeyModifiers::SHIFT, &mut completions)
                        {
                            view.message = Some(format!("Could not mark reply as read: {error}"));
                        }
                        continue;
                    }
                    let previous_terminal = view.terminals.borrow().active;
                    let wants_preview = matches!(&incoming, Event::Key(key)
                        if key.code == KeyCode::F(5) && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT));
                    let terminal_key = packet.key.as_ref().or(unnormalized_mode_key.as_ref());
                    let terminal_input = if forward_released_key {
                        view.terminals.borrow_mut().forward_input(&incoming, terminal_key)
                    } else if view.terminal_focused() && !wants_preview {
                        view.terminals.borrow_mut().input_rich(&incoming, terminal_key)
                    } else { Ok(crate::inline_terminal::Input::Pass) };
                    match terminal_input {
                        Ok(result @ (crate::inline_terminal::Input::Consumed | crate::inline_terminal::Input::Reattached)) => {
                            let active = view.terminals.borrow().active;
                            if previous_terminal != active || matches!(result, crate::inline_terminal::Input::Reattached) {
                                let folder = view.terminals.borrow().active_folder();
                                if let Some(folder) = folder {
                                    view.folder_navigation.selected_child = None;
                                    browser.open_folder(folder.clone());
                                    let mut terminals = view.terminals.borrow_mut();
                                    terminals.sync_folder(Some(&folder));
                                }
                                if active.is_some() && view.drawer_open { view.toggle_drawer(); }
                                view.focus = 1; view.git_focus = false;
                            }
                            continue;
                        },
                        Ok(crate::inline_terminal::Input::Pass) if forward_released_key => continue,
                        Ok(crate::inline_terminal::Input::Pass) => (),
                        Err(error) => { view.message = Some(error.to_string()); continue; }
                    }
                    if let Event::Paste(text)=&incoming {
                        if view.paste_workspace_search(text) { continue; }
                        if let Some(destination) = &mut view.creation_destination {
                            destination.picker.paste(&mut destination.input, text);
                        }
                        if let Some(modal)=view.discard.as_mut(){modal.paste(text);}
                        if let Some(modal)=view.worktree_create.as_mut(){modal.paste(text);}
                        if let Some(modal)=view.folder_move.as_mut(){modal.paste(text);}
                        if let Some(modal)=view.relink.as_mut(){if !modal.busy && !modal.reviewing(){if let Some(picker)=modal.picker.as_mut(){modal.error=None;picker.paste(&mut modal.input,text);}}}
                    }
                    if let Event::Key(key) = incoming {
                        let was_help = view.help;
                        let folder_focused = view.focus == 0 && !view.git_focus && view.coalesce_navigation();
                        let now = std::time::Instant::now();
                        view.folder_navigation.observe(key, folder_focused, now);
                        if let Some(code) = input_reader.take_navigation_release() {
                            view.folder_navigation.observe(KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Release), folder_focused, now);
                        }
                        let action = handle_mapped_key(&mut browser, &mut view, key);
                        if was_help && !view.help && key.code == KeyCode::Enter {
                            // An activation must not also accept a newly opened modal or
                            // resume the underlying session through queued Enter repeats.
                            while view.dialog_area == view.drawer_open && input_reader.poll(Duration::ZERO)? {
                                let _ = input_reader.read()?;
                            }
                        }
                        action
                    } else { continue; }
                };
                    let task_area = view.task_area();
                    match action {
                        Action::OpenSessionRelease | Action::OpenFolderSessionsRelease => {
                            let folder = action == Action::OpenFolderSessionsRelease;
                            let targets = if folder { folder_release_targets(&browser, &view) } else { release_targets(&browser, &view) };
                            let result = targets.and_then(|targets| {
                                let state = coordination_state_dir(&browser).ok_or("Persistent state is required to stop a session.")?.to_owned();
                                if folder {
                                    view.session_release = Some(crate::session_release_ui::Modal::new(state, targets, true));
                                } else {
                                    let target = targets.into_iter().next().ok_or("Select an open session first.")?;
                                    if mutation_running || pending.iter().any(Option::is_some) {
                                        return Err("Wait for the current operation to finish, then try again.".into());
                                    }
                                    view.start_single_stop(state, target, None);
                                }
                                Ok(())
                            });
                            if let Err(reason) = result {
                                view.stop_error(&browser, reason);
                            }
                        }
                        Action::ApplySessionRelease => {
                            if mutation_running || pending.iter().any(Option::is_some) {
                                if let Some(modal) = view.session_release.as_mut() {
                                    modal.wait_for_operation();
                                }
                            } else if session_navigation::consume_stop_confirmation(&mut view)
                                && let Some(modal) = view.session_release.as_mut()
                            {
                                if let Some((state, target, plan)) = modal.group_choice() {
                                    view.session_release = None;
                                    view.start_single_stop(state, target, Some(plan));
                                } else if let Some(target) = modal.pending_target().cloned() {
                                    // A confirmation transferred from an older view carries its reviewed identity.
                                    let state = modal.state_dir().to_owned();
                                    view.session_release = None;
                                    view.start_single_stop(state, target, None);
                                } else {
                                    modal.start(&view.terminals.borrow());
                                }
                            }
                        }
                        Action::ReviewReleaseFollowUp => {
                            if let Some(modal) = view.session_release.as_mut() {
                                modal.review_follow_up();
                            }
                        }
                        Action::BackToReleaseResults => {
                            if let Some(modal) = view.session_release.as_mut() {
                                modal.back_to_results();
                            }
                        }
                        Action::ConfirmReleaseFollowUp => {
                            if let Some(modal) = view.session_release.as_mut() {
                                if mutation_running || pending.iter().any(Option::is_some) {
                                    modal.wait_for_operation();
                                } else {
                                    modal.start_follow_up(&view.terminals.borrow());
                                }
                            }
                        }
                        Action::CloseSessionRelease => {
                            if session_navigation::consume_stop_confirmation(&mut view) {
                                view.session_release = None;
                            }
                        }
                        Action::ArchiveSession => {
                            let target = if pending.iter().any(Option::is_some) {
                                Err("Wait for resume preparation to finish, then try archiving again.".into())
                            } else {
                                session_archive_target(&browser, &view)
                            };
                            match target {
                                Ok(target) => {
                                    let Some(state) = relocation_state.clone() else { continue };
                                    let local = view.terminals.borrow().session_terminals(&target.session.key);
                                    view.message = None;
                                    view.discard = Some(crate::worktree_discard_ui::Modal::for_archive(state, target, local));
                                }
                                Err(reason) => {
                                    view.error_dialog = Some(crate::error_dialog::ErrorDialog::new(
                                        "Archive session", "Could not start archiving.", reason,
                                    ));
                                }
                            }
                        }
                        Action::ReviewArchiveRelease => {}
                        Action::CopyDiscardReport => {
                            if let Some(modal) = &mut view.discard {
                                modal.copy_report();
                            }
                        }
                        Action::OpenSessionDelete => {
                            match session_delete_target(&browser, &view) {
                                Ok(target) => {
                                    let Some(state) = relocation_state.clone() else { continue };
                                    let local = view.terminals.borrow().session_terminals(&target.session.key);
                                    view.discard = Some(crate::worktree_discard_ui::Modal::for_session(state, target, local));
                                }
                                Err(reason) => view.message = Some(reason),
                            }
                        }
                        Action::OpenDiscard | Action::RecoverDiscard => {
                            if let Some(reason) = crate::worktree_discard_ui::unavailable(&browser) {
                                view.message = Some(reason.into());
                                continue;
                            }
                            let Some(state) = relocation_state.clone() else { continue };
                            let journal = match crate::worktree_discard::pending(&state) {
                                Ok(journal) => journal,
                                Err(error) => { view.message = Some(error); continue; }
                            };
                            view.discard_recovery_root = journal.as_ref().map(|journal| journal.root().to_owned());
                            let selected = crate::worktree_discard_ui::selected(&browser);
                            if matches!(action, Action::OpenDiscard)
                                && let Some(journal) = &journal
                                && Some(journal.root()) != selected
                            {
                                view.message = Some(format!(
                                    "Choose Review unfinished discard from Actions for {}.",
                                    crate::browser::safe_text(&journal.root().display().to_string())
                                ));
                                continue;
                            }
                            let Some(root) = journal.as_ref().map(|journal| journal.root()).or(selected) else { continue };
                            let local = view.terminals.borrow().worktree_terminals(root);
                            let sources = crate::folder_move_ui::sources(&browser);
                            view.discard = Some(crate::worktree_discard_ui::Modal::new(state, sources, selected.map(ToOwned::to_owned), journal, local));
                        }
                        Action::CloseDiscard => view.discard = None,
                        Action::ReviewDiscardTerminals => {
                            if let Some(modal) = view.discard.as_mut() { modal.review_terminals(); }
                        }
                        Action::ConfirmDiscardTerminals => {
                            if let Some(modal) = view.discard.as_mut() {
                                modal.confirm_terminals(&mut view.terminals.borrow_mut());
                            }
                        }
                        Action::RetryDiscard | Action::ReleaseDiscardIdle | Action::ApplyDiscard => {
                            if let Some(modal) = view.discard.as_mut() {
                                let local = modal.terminals(&view.terminals.borrow());
                                let apply = matches!(action, Action::ApplyDiscard);
                                let resume = matches!(action, Action::RetryDiscard) && modal.resuming_worktree();
                                if (apply || resume) && local.is_empty() {
                                    if let Some(target) = modal.terminal_target() {
                                        let reservation = view.terminals.borrow_mut().reserve(target);
                                        match reservation {
                                            Ok(()) => {
                                                if apply { modal.start(); } else { modal.start_resume(); }
                                                if !modal.executing() { view.terminals.borrow().release(); }
                                            }
                                            Err(error) => modal.terminal_error(error.to_string()),
                                        }
                                    }
                                } else {
                                    modal.refresh(local, matches!(action, Action::ReleaseDiscardIdle));
                                }
                            }
                        }
                        Action::OpenFolderMove=>{
                            if let Some(reason)=crate::folder_move_ui::unavailable(&browser){view.message=Some(reason);continue;}
                            if let FolderFilter::Path(path)=&browser.folder {
                                view.folder_move=Some(crate::folder_move_ui::Modal::new(path.clone(),launch_dir.clone()));
                            }
                        },
                        Action::CloseFolderMove=>{
                            if let Some(modal)=view.folder_move.as_mut(){modal.stop_release().await;}
                            if let Some(task)=folder_task[task_area].take(){task.abort();}
                            view.folder_move=None;
                        },
                        Action::PreviewFolderMove=>{
                            let Some(modal)=view.folder_move.as_mut() else {continue};
                            let Some(state)=relocation_state.clone() else {continue};
                            modal.stop_release().await;
                            let target=match modal.target() {
                                Ok(p)=>p,Err(e)=>{modal.message=Some(e);continue;}
                            };
                            let sources=crate::folder_move_ui::sources(&browser);
                            let old=modal.old.clone();modal.busy=true;
                            modal.message=Some("Checking all configured Codex sources…".into());
                            folder_task[task_area]=Some(tokio::spawn(async move{
                                FolderMoveResult::Preview(crate::folder_move::preview(sources,old,target,&state).await)
                            }));
                        },
                        Action::ApplyFolderMove=>{
                            let Some(modal)=view.folder_move.as_mut() else {continue};
                            modal.stop_release().await;
                            let Some(plan)=modal.plan.clone() else {continue};
                            let Some(state)=relocation_state.clone() else {continue};
                            let sources=crate::folder_move_ui::sources(&browser);
                            let recovery=modal.recovery;modal.busy=true;modal.executing=true;
                            let tx=folder_tx[task_area].clone();
                            folder_task[task_area]=Some(tokio::spawn(async move{
                                FolderMoveResult::Applied(crate::folder_move::execute(plan,state,sources,recovery,tx).await)
                            }));
                        },
                        Action::CloseInformation => {
                            while view.dialog_area == view.drawer_open && input_reader.poll(Duration::ZERO)? { let _ = input_reader.read()?; }
                        },
                        Action::CopyInformation => {
                            if let Some(info)=view.info.as_mut(){ info.dialog.start_copy(); }
                        },
                        Action::CopyErrorReport => {
                            if let Some(dialog)=view.error_dialog.as_mut(){dialog.start_copy();}
                        }
                        Action::CancelRelink => {
                            if let Some(task)=relink_task[task_area].take(){task.abort();}
                            view.relink=None;
                        }
                        Action::OpenRelink | Action::OpenRecoveryRelink | Action::OpenFork => {
                            let fork = action == Action::OpenFork;
                            let from_recovery = action == Action::OpenRecoveryRelink;
                            let session = if fork {
                                fork_session(&browser, &view)
                            } else if from_recovery {
                                view.session_recovery.as_ref()
                                    .ok_or_else(|| "Session recovery is no longer open.".to_owned())
                                    .and_then(|picker| picker.relink_session(&browser))
                            } else if let Some(key) = view.relink_selection.take() {
                                browser.saved_session(&key).ok_or_else(|| "The conversation is no longer available.".into())
                                    .and_then(|session| relink_blocker(&browser, &session).map_or(Ok(session), Err))
                            } else {
                                relink_session(&browser, &view)
                            };
                            let session = match session {
                                Ok(session) => session,
                                Err(reason) => { view.message = Some(reason); continue; }
                            };
                            let branches_only = fork || (!from_recovery && detached_git_session(&browser, &view));
                            let picker = if fork {
                                let Some(origin) = session.cwd.clone() else { continue; };
                                crate::path_picker::Picker::for_branch_checkout(launch_dir.clone(), origin)
                            } else {
                                crate::path_picker::Picker::for_session_move(launch_dir.clone(), &browser, session.cwd.as_deref(), branches_only)
                            };
                            let input = String::new();
                            if !fork {
                                let Some((binary,source))=browser.specs.iter().find_map(|s|match s{crate::browser::SourceSpec::Codex{binary,source} if source.id==session.key.source_id=>Some((binary.clone(),source.clone())),_=>None}) else {continue};
                                let Some(state)=relocation_state.clone() else {continue};
                                let selected=session.clone();
                                let target=launch_dir.clone();
                                relink_task[task_area]=Some(tokio::spawn(async move {
                                    match crate::family_inventory::has_parent(&binary,&source,&selected).await {
                                        Ok(true) => RelinkResult::Preview(crate::family_relink::preview(&binary,&source,&state,&selected,&target).await.map_err(Into::into)),
                                        Ok(false) => RelinkResult::ChooseDestination,
                                        Err(e) => RelinkResult::Preview(Err(e.into())),
                                    }
                                }));
                            }
                            view.relink = Some(RelinkModal { standalone: None, session, input, picker: Some(picker), preview: None, family: None, recovery: false, busy: !fork, executing: false, error: None, fork });
                        }
                        Action::RecoverRelink => {
                            refresh_recovery(relocation_state.as_deref(), &mut view);
                            if !view.recovery_available { continue; }
                            let Some(state)=&relocation_state else{view.message=Some("No persistent state directory.".into());continue};
                            let queue=match crate::move_session::recovery::queue(state){Ok(v)=>v,Err(e)=>{view.message=Some(e);continue;}};
                            let folder=match crate::folder_move::pending(state){Ok(j)=>j,Err(e)=>{view.message=Some(e);continue;}};
                            let total=queue.len()+usize::from(folder.is_some());
                            let crate::move_session::recovery::Queue{families,singles:journals,live}=queue;
                            let index=view.recovery_index%total.max(1);
                            view.recovery_index=(index+1)%total.max(1);
                            view.folder_move=None;view.relink=None;
                            if let Some(plan)=families.get(index).cloned(){
                                    let session=plan.selected().clone();
                                    let input=plan.destination().display().to_string();
                                    let state=state.clone();
                                    let Some((binary,source))=browser.specs.iter().find_map(|s|match s{crate::browser::SourceSpec::Codex{binary,source} if source.id==session.key.source_id=>Some((binary.clone(),source.clone())),_=>None}) else {view.message=Some("Relink source is no longer configured.".into());continue};
                                    view.relink=Some(RelinkModal{standalone:None,session,input,picker:None,preview:None,family:None,recovery:true,busy:true,executing:false,error:None,fork:false});
                                    relink_task[task_area]=Some(tokio::spawn(async move {
                                        RelinkResult::Preview(crate::family_relink::review_recovery(&binary,&source,&state,plan).await.map_err(Into::into))
                                    }));
                                    continue;
                                }
                            let index=index-families.len();
                            if let Some(id)=index.checked_sub(journals.len()).and_then(|i|live.get(i)) {
                                view.message=Some(format!("Live move awaiting verification. Run tracr recover preview {id}"));
                                continue;
                            }
                            if index==journals.len()+live.len() {
                                if let Some(j)=folder{view.folder_move=Some(crate::folder_move_ui::Modal::recover(j));continue;}
                            }
                            if let Some(j)=journals.get(index){
                                    let p=j.preview.clone();
                                    let session=crate::domain::SessionSummary{key:p.key.clone(),title:"Unfinished relocation".into(),cwd:Some(p.old.clone()),created_at:p.created_at,updated_at:0,archived:p.archived,can_accept_direct_input:None,source_kind:None,attached_to_thread_id:None,subagent:None,git:None};
                                    view.relink=Some(RelinkModal{standalone:None,session,input:p.target.display().to_string(),picker:None,preview:Some(p),family:None,recovery:true,busy:false,executing:false,error:Some(format!("Recorded phase: {}. Enter attempts guarded completion. u cycles through {} unfinished operation(s).",j.phase,total)),fork:false});
                                }else{view.message=Some("No unfinished relocations.".into());}
                        }
                        Action::RefreshTerminals | Action::StopTerminals => {
                            let Some(modal)=view.relink.as_mut() else {continue};
                            let Some(p)=modal.preview.clone() else {continue};
                            if modal.recovery {continue;}
                            let Some(dialog)=view.terminal_recovery.as_mut() else {continue};
                            let reviewed=dialog.reviewed();
                            let Some((binary,source))=browser.specs.iter().find_map(|s|match s{crate::browser::SourceSpec::Codex{binary,source} if source.id==p.key.source_id=>Some((binary.clone(),source.clone())),_=>None}) else {continue};
                            let Some(state)=relocation_state.clone() else {continue};
                            if action==Action::StopTerminals && reviewed.is_none() {continue;}
                            dialog.busy=true;modal.busy=true;modal.executing=true;
                            let tx=relink_tx[task_area].clone();
                            relink_task[task_area]=Some(tokio::spawn(async move {
                                if action==Action::RefreshTerminals {
                                    RelinkResult::Terminals(crate::providers::codex_terminals::inspect(&binary,&source,&p).await)
                                } else {
                                    match crate::providers::codex_terminals::stop_reviewed(&binary,&source,&p,&reviewed.unwrap()).await {
                                        Ok(()) => RelinkResult::Applied(crate::relocation::execute_with_progress(&binary,&source,&state,p,false,Some(tx)).await),
                                        Err(error) => RelinkResult::Terminals(Err(error)),
                                    }
                                }
                            }));
                        }
                        Action::PreviewRelink | Action::ApplyRelink => {
                            let Some(modal)=view.relink.as_mut() else{continue};
                            let Some((binary,source))=browser.specs.iter().find_map(|s|match s{crate::browser::SourceSpec::Codex{binary,source} if source.id==modal.session.key.source_id=>Some((binary.clone(),source.clone())),_=>None}) else {modal.error=Some("Session source is no longer configured.".into());continue};
                            if modal.fork {
                                if action == Action::PreviewRelink {
                                    let Some((_, target)) = modal.picker.as_ref().and_then(|p| p.worktree_validation(&modal.input)) else { continue; };
                                    modal.input = target.display().to_string();
                                    modal.picker = None;
                                    view.relink_scroll = 0;
                                    view.relink_back = false;
                                } else {
                                    let parent = modal.session.clone();
                                    let target = PathBuf::from(&modal.input);
                                    modal.busy = true;
                                    modal.executing = true;
                                    relink_task[task_area] = Some(tokio::spawn(async move {
                                        RelinkResult::Forked(crate::providers::codex::fork_into_checkout(&binary, &source, &parent, &target).await)
                                    }));
                                }
                                continue;
                            }
                            if action==Action::PreviewRelink || modal.standalone.is_some() {
                                let Some(picker) = modal.picker.as_ref() else { continue };
                                let Some(attempt) = picker.session_target(&modal.input) else {
                                    modal.error = Some("Choose a destination or enter a directory.".into()); continue;
                                };
                                let branch_origin = picker.branch_origin();
                                if picker.branches_only && branch_origin.is_none() {
                                    modal.error = Some("The original checkout is unavailable.".into()); continue;
                                }
                                let Some(state)=relocation_state.clone() else{continue};
                                let approval = modal.standalone.take();
                                modal.executing = approval.is_some();
                                let session=modal.session.clone();modal.busy=true;modal.error=None;
                                relink_task[task_area]=Some(tokio::spawn(async move {
                                    let target = match crate::path_picker::validate_session_target(&attempt, branch_origin.as_deref()).await {
                                        Ok(target) => target,
                                        Err(error) => return RelinkResult::DestinationError(error),
                                    };
                                    match crate::family_relink::review_client(&binary, &source, &state, &session, &target, approval.as_ref()).await {
                                        Ok(Some(review)) => return RelinkResult::Standalone(review),
                                        Ok(None) => {}
                                        Err(error) => return RelinkResult::Preview(Err(error.into())),
                                    }
                                    let result = crate::family_relink::preview(&binary, &source, &state, &session, &target).await;
                                    match crate::path_picker::validate_session_target(&attempt, branch_origin.as_deref()).await {
                                        Ok(current) if current == target => {}
                                        Ok(_) => return RelinkResult::DestinationError("The destination changed. Choose the directory again.".into()),
                                        Err(error) => return RelinkResult::DestinationError(error),
                                    }
                                    RelinkResult::Preview(result.map_err(Into::into))
                                }));
                            } else {
                                if let Some(plan)=modal.family.clone() {
                                    let Some(state)=relocation_state.clone() else {continue};
                                    let recovery=modal.recovery;
                                    let origin=modal.picker.as_ref().filter(|picker|picker.branches_only).and(modal.session.cwd.clone());
                                    modal.busy=true;
                                    modal.executing=true;
                                    relink_task[task_area]=Some(tokio::spawn(async move {
                                        if let Some(origin)=origin && let Err(error)=crate::worktrees::validate_branch(&origin,plan.destination()).await {
                                            return RelinkResult::FamilyApplied(Err(error));
                                        }
                                        let processes=plan.processes.clone();
                                        RelinkResult::FamilyApplied(match crate::family_relink::execute(&binary,&source,&state,plan,recovery).await {
                                            Ok(()) => Ok(processes.finish(&source.home).await),
                                            Err(error) => Err(error),
                                        })
                                    }));
                                    continue;
                                }
                                let Some(p)=modal.preview.clone() else{continue};
                                let Some(state)=relocation_state.clone() else{continue};
                                let recovery=modal.recovery;modal.busy=true;modal.executing=true;modal.error=None;
                                let tx=relink_tx[task_area].clone();
                                let origin = modal.picker.as_ref().filter(|picker| picker.branches_only)
                                    .and(modal.session.cwd.clone());
                                relink_task[task_area] = Some(tokio::spawn(async move {
                                    if let Some(origin) = origin
                                        && let Err(error) = crate::worktrees::validate_branch(&origin, &p.target).await
                                    {
                                        return RelinkResult::Applied(crate::relocation::Outcome::Rejected(error.into()));
                                    }
                                    RelinkResult::Applied(crate::relocation::execute_with_progress(&binary,&source,&state,p,recovery,Some(tx)).await)
                                }));
                            }
                        }
                        Action::Quit => {
                            if mutation_running { view.message = Some("Wait for the running operation to finish before quitting.".into()); }
                            else { break; }
                        },
                        Action::Refresh => {
                            view.message = None;
                            refresh_recovery(relocation_state.as_deref(), &mut view);
                            browser.invalidate_git(); discovery.refresh(&mut browser);
                        }
                        Action::CancelResume => {
                            pending[task_area].take();
                            view.preparing = false;
                            view.message = Some("Resume cancelled.".into());
                            // Cancellation may interrupt an RPC frame. Reconnect rather than reuse it.
                            browser.invalidate_git(); discovery.refresh(&mut browser);
                        }
                        Action::ConfirmStartupProject => confirm_startup_project(&mut browser, &mut view).await,
                        Action::DismissStartupProject => dismiss_startup_project(&browser, &mut view),
                        Action::CreateProject | Action::NewProjectSession => {
                            handle_project_action(action, &mut browser, &mut view).await;
                        }
                        Action::OpenProjectTranscripts => open_project_transcripts(&browser, &mut view).await,
                        Action::ReadProjectTranscript => read_project_transcript(&browser, &mut view),
                        Action::ChooseSessionWorktree => {
                            if let Some(workspace) = &view.workspace.active
                                && let Some(common_dir) = workspace.common_dir()
                            {
                                match new_session_worktree_picker(&mut browser, common_dir, &workspace.selected_path, false).await {
                                    Ok(picker) => view.worktree_picker = Some(picker),
                                    Err(error) => view.message = Some(error),
                                }
                            }
                        }
                        Action::ChooseTranscriptWorktree => choose_transcript_worktree(&mut browser, &mut view).await,
                        Action::RetryWorktreeSession => {
                            let Some((path, source)) = view.error_dialog.take().and_then(|mut dialog| dialog.retry_worktree_session.take()) else { continue; };
                            launch_worktree_session(&browser, &mut view, path, source, retry_terminal_host(), transcript_capture.as_mut()).await;
                        }
                        Action::CreateNew(index) => {
                            let continuation = view.transcript_dialogs.continuation.take();
                            let folder = if view.new_session_dialog { view.creation_folder.clone() } else { view.creation_folder.take() };
                            let Some(path) = folder else { continue; };
                            let automatic = std::mem::take(&mut view.automatic_creation);
                            if automatic {
                                let matching: Vec<_> = view.terminals.borrow().open_terminals()
                                    .filter(|terminal| browser.folder_matches_path(&path, &terminal.folder))
                                    .map(|terminal| terminal.id).collect();
                                let has_sessions = browser.folder_has_unarchived_sessions(&FolderFilter::Path(path.clone()));
                                if let [id] = matching.as_slice()
                                    && !has_sessions
                                {
                                    session_navigation::open(&mut browser, &mut view, *id);
                                    continue;
                                }
                                if has_sessions || !matching.is_empty() || browser.loading()
                                    || browser.diagnostics().iter().any(|source| !source.complete)
                                {
                                    view.message = Some("Folder sessions changed. Press Enter to select an existing session.".into());
                                    continue;
                                }
                            }
                            if let Err(reason) = retry_terminal_host() {
                                view.message = Some(reason);
                                continue;
                            }
                            view.message = None;
                            let spec = &browser.specs[index];
                            let draft = if let Some(record) = &continuation {
                                match record.prepare_draft(&path).await {
                                    Ok(draft) => Some(draft),
                                    Err(error) => {
                                        view.message = Some(error);
                                        continue;
                                    }
                                }
                            } else { None };
                            let command = match spec.prepare_interactive_new(&path).await {
                                Ok(command) => command,
                                Err(error) => {
                                    view.message = Some(error);
                                    continue;
                                }
                            };
                            let capture_observation = crate::capture::Observation::now();
                            let previous_terminals: std::collections::BTreeSet<_> = view.terminals.borrow()
                                .open_terminals().map(|terminal| terminal.id).collect();
                            let title = crate::inline_terminal::titles::untitled(&path);
                            save_folder(&mut browser, last_folder.as_deref(), &mut view);
                            if automatic {
                                match session_navigation::launch(&mut browser, &mut view, &command, None, title, true) {
                                    Ok(session_navigation::OpenOutcome::Opened) => {
                                        let active = view.terminals.borrow().active;
                                        if active.is_some() {
                                            session_navigation::open_local(&mut browser, &mut view);
                                        }
                                    }
                                    Ok(session_navigation::OpenOutcome::Jumped | session_navigation::OpenOutcome::Failed) => (),
                                    Err(error) => view.message = Some(format!("Could not start session: {error}")),
                                }
                            } else {
                                let launched = view.terminals.get_mut().launch(&command, None, title);
                                match launched {
                                    Ok(()) => {
                                        if view.new_session_dialog && browser.folder != FolderFilter::Path(path.clone()) {
                                            open_session_folder(&mut browser, &path);
                                            if view.workspace.active.is_none() {
                                                last_folder = Some(path.clone());
                                                save_folder(&mut browser, Some(&path), &mut view);
                                            }
                                        }
                                        view.new_session_dialog = false;
                                        view.source_picker = None;
                                        view.creation_folder = None;
                                        show_terminal(&mut view);
                                        if let Some(draft) = draft
                                            && let Some(id) = view.terminals.get_mut().active
                                        {
                                            view.transcript_drafts.open(id, draft);
                                            if view.drawer_open { view.toggle_drawer(); }
                                        }
                                    }
                                    Err(error) => view.message = Some(format!("Could not start session: {error}")),
                                }
                            }
                            if let Some(capture) = &mut transcript_capture {
                                for terminal in view.terminals.borrow().open_terminals()
                                    .filter(|terminal| !previous_terminals.contains(&terminal.id))
                                {
                                    capture.mark_new(terminal.id, capture_observation.clone(), continuation.as_ref().map(|record| record.id.clone()));
                                }
                            }
                        }
                        Action::ResumeSelected => {
                            let key = view.resume_selection.take().or_else(|| browser.selected.clone());
                            let Some(key) = key else { continue; };
                            if let Some(outcome) = session_navigation::reuse(&mut browser, &mut view, &key) {
                                if outcome == session_navigation::OpenOutcome::Opened {
                                    let active = view.terminals.borrow().active;
                                    if active.is_some() {
                                        session_navigation::open_local(&mut browser, &mut view);
                                    }
                                    browser.selected = Some(key.clone());
                                }
                                continue;
                            }
                            if let Some(session) = browser.saved_session(&key) {
                                if let Some(reason) = crate::domain::resume_blocker(&session) {
                                    view.message = Some(reason.into());
                                    continue;
                                }
                                match browser.resume_provider(&session.key) {
                                    Ok(provider) => {
                                        if let Err(reason) = retry_terminal_host() {
                                            view.message = Some(reason);
                                            continue;
                                        }
                                        let observed_cwd = browser
                                            .details
                                            .get(&session.key)
                                            .and_then(|r| r.as_ref().ok())
                                            .and_then(|s| s.as_ref())
                                            .map(|s| s.cwd.clone())
                                            .unwrap_or_else(|| session.cwd.clone());
                                        view.preparing = true;
                                        view.message = None;
                                        pending[task_area] = Some(PendingResume {
                                            origin: browser.folder.clone(),
                                            observed_cwd,
                                            task: tokio::spawn(async move {
                                                provider.prepare_resume(&session).await
                                            }),
                                        });
                                    }
                                    Err(error) => view.message = Some(error),
                                }
                            }
                        }
                        Action::Continue => {}
                    }
            }
            // Let the runtime service I/O and timers between blocking terminal polls.
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        Ok(())
    }
    .await;
    // Stop generating key events as soon as we stop reading them. Background
    // cleanup can outlast the release of the keys that closed the window.
    guard.stop_reporting();
    pointer.invalidate(&mut view);
    view.workspace.shutdown().await;
    view.checkout_preview.shutdown().await;
    view.session_preview.get_mut().shutdown().await;
    view.terminals.get_mut().shutdown().await;
    git_watch.stop();
    terminal_git_watch.stop();
    drop(activity_watches);
    view.history.shutdown().await;
    status_monitor.shutdown().await;
    git_discovery.shutdown().await;
    view.commit_info = None;
    view.hidden_dialogs.commit_info = None;
    view.working_changes = None;
    view.working_changes_dialog = None;
    view.hidden_dialogs.working_changes_dialog = None;
    crate::git::drain_reads().await;
    drop(pending);
    discovery.close(&mut browser).await;
    save_folder(&mut browser, last_folder.as_deref(), &mut view);
    terminal_images.draw(terminal.backend_mut(), Rect::default(), None)?;
    guard.suspend()?;
    if let Some(warning) = browser.state_warning.as_ref() {
        eprintln!("tracr: {}", safe_text(warning));
    }
    if reloading && outcome.is_ok() {
        dev_reload.acknowledge()?;
    }
    outcome
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;
    use crate::domain::RuntimeStatus;

    #[test]
    fn browser_modal_dims_the_current_drawer_and_restores_it_on_close() {
        let mut browser = entry_fixture(3, 1);
        let mut view = folder_view();
        view.message = Some("Browser footer".into());
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();

        for (width, height) in [(120, 40), (80, 24), (60, 20), (40, 16), (10, 3)] {
            terminal.backend_mut().resize(width, height);
            terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
            let original = terminal.backend().buffer().clone();
            view.error_dialog = Some(crate::error_dialog::ErrorDialog::new(
                "Modal error",
                "",
                "The operation failed",
            ));
            terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
            let buffer = terminal.backend().buffer();
            let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
            if width >= 40 {
                assert!(text.contains("Modal error"));
                assert!(buffer.content.iter().any(|cell| cell.fg == Color::Cyan));
            }
            // A large foreground dialog can entirely cover the workspace in a small terminal.
            if width >= 80 {
                assert!(
                    buffer
                        .content
                        .iter()
                        .any(|cell| cell.modifier.contains(Modifier::DIM))
                );
            }
            if width < 40 {
                assert!(text.starts_with("tracr: enl"));
                assert!(buffer[(0, 0)].modifier.is_empty());
            }
            press(&mut browser, &mut view, KeyCode::Esc);
            terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
            assert_eq!(terminal.backend().buffer(), &original);
        }
    }

    #[test]
    fn recovery_dialog_owns_the_foreground_during_relocation() {
        let browser = entry_fixture(1, 1);
        let view = View {
            relink: Some(RelinkModal {
                standalone: None,
                family: None,
                session: browser.visible()[0].clone(),
                input: "/new".into(),
                picker: None,
                preview: None,
                recovery: false,
                busy: false,
                executing: false,
                error: None,
                fork: false,
            }),
            terminal_recovery: Some(crate::terminal_recovery::Dialog::still_loaded(
                "Session 0",
                "/tmp",
                "/new",
            )),
            message: Some("Browser footer".into()),
            terminal_background: Some([255, 255, 255]),
            ..View::default()
        };
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let buffer = terminal.backend().buffer();
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("Session is still loaded"));
        assert!(!text.contains("Move session"));
        assert_eq!(buffer[(0, 39)].symbol(), "[");
        assert_eq!(buffer[(0, 39)].fg, Color::Rgb(219, 219, 219));
    }

    #[tokio::test]
    async fn open_session_columns_use_checkout_ownership_and_folder_names() {
        use crate::domain::RuntimeStatus;
        use crate::git_sessions::tests::{add_session, fixture};
        use std::path::Path;

        let (mut browser, _) = fixture().await;
        let id = "/repo/.git";
        let repo = browser.repositories.get_mut(Path::new(id)).unwrap();
        repo.worktrees[0].branch_status = Some(crate::git::BranchStatus::Default);
        repo.worktrees[1].branch = Some("refs/heads/fix/menu".into());
        for (cwd, root) in [
            ("/repo", "/repo"),
            ("/repo/src", "/repo"),
            ("/worktree", "/worktree"),
            ("/worktree/src", "/worktree"),
        ] {
            add_session(&mut browser, cwd, cwd, root, id, RuntimeStatus::Idle, 1);
            let (branch, project) = open_session_labels(None, &browser, Some(Path::new(cwd)));
            assert_eq!(project, "repo");
            assert_eq!(
                branch.to_string(),
                if root == "/worktree" {
                    "fix/menu"
                } else {
                    "⑃ main"
                }
            );
        }
        browser
            .repositories
            .get_mut(Path::new(id))
            .unwrap()
            .worktrees[1]
            .branch = None;
        assert_eq!(
            open_session_labels(None, &browser, Some(Path::new("/worktree/src"))),
            (Line::default(), "repo".into())
        );
        browser
            .repository_errors
            .insert(id.into(), "Unavailable".into());
        assert_eq!(
            open_session_labels(None, &browser, Some(Path::new("/repo/src")))
                .0
                .to_string(),
            "main"
        );
        for (cwd, project) in [
            (Some("/Clients/Sketches"), "Sketches"),
            (Some("/"), ""),
            (None, ""),
        ] {
            assert_eq!(
                open_session_labels(None, &browser, cwd.map(Path::new)),
                (Line::default(), project.into())
            );
        }
    }

    #[tokio::test]
    async fn open_session_colors_only_the_branch_glyph() {
        use crate::git::BranchStatus;
        use crate::git_sessions::tests::{add_session, fixture};
        use ratatui::{buffer::Buffer, widgets::Widget};
        use std::path::Path;

        let (mut browser, _) = fixture().await;
        let id = "/repo/.git";
        add_session(
            &mut browser,
            "session",
            "/repo",
            "/repo",
            id,
            RuntimeStatus::Idle,
            1,
        );
        let row = OpenSessionPicker::rows(&browser).remove(0);
        let ordinary = ratatui::buffer::Cell::default()
            .style()
            .fg(Color::Cyan)
            .bg(Color::Blue);
        for (name, status, glyph, glyph_style) in [
            (
                "master",
                BranchStatus::Default,
                "⑃",
                ordinary.fg(Color::Red).add_modifier(Modifier::DIM),
            ),
            ("merged", BranchStatus::Merged, "⑃", ordinary),
            (
                "open",
                BranchStatus::Open,
                "⑂",
                ordinary.fg(crate::activity_animation::LAVENDER),
            ),
        ] {
            let tree = &mut browser
                .repositories
                .get_mut(Path::new(id))
                .unwrap()
                .worktrees[0];
            tree.branch = Some(format!("refs/heads/{name}"));
            tree.branch_status = Some(status);
            let line = open_session_line(
                &View::default(),
                &browser,
                &row,
                String::new(),
                60,
                4000,
                [Span::default(), Span::default()],
            );
            let area = Rect::new(0, 0, 60, 1);
            let mut buffer = Buffer::empty(area);
            line.style(ordinary).render(area, &mut buffer);
            let cells = &buffer.content;
            let start = cells.iter().position(|c| c.symbol() == glyph).unwrap();
            assert_eq!(cells[start].style(), glyph_style);
            for (cell, expected) in cells[start + 1..].iter().zip(format!(" {name}").chars()) {
                assert_eq!(cell.symbol(), expected.to_string());
                assert_eq!(cell.style(), ordinary);
            }
        }
    }

    #[tokio::test]
    async fn open_session_columns_align_clip_and_hide_in_order() {
        use crate::domain::RuntimeStatus;
        use crate::git_sessions::tests::{add_session, fixture};
        use std::path::Path;
        use unicode_width::UnicodeWidthStr;

        let (mut browser, _) = fixture().await;
        let id = "/repo/.git";
        let repo = browser.repositories.get_mut(Path::new(id)).unwrap();
        repo.worktrees[1].branch = Some("refs/heads/fix/界".into());
        repo.worktrees[1].branch_status = Some(crate::git::BranchStatus::Open);
        add_session(
            &mut browser,
            "A very long title that needs to be shortened",
            "/worktree/src",
            "/worktree",
            id,
            RuntimeStatus::Idle,
            1,
        );
        let mut row = OpenSessionPicker::rows(&browser).remove(0);
        let render = |browser: &Browser, row: &OpenSessionRow, width| {
            open_session_line(
                &View::default(),
                browser,
                row,
                "└─ ".into(),
                width,
                4000,
                [Span::raw(" "), Span::raw(" ")],
            )
            .to_string()
        };
        let root = open_session_line(
            &View::default(),
            &browser,
            &row,
            String::new(),
            60,
            4000,
            [Span::raw(" "), Span::raw(" ")],
        )
        .to_string();
        assert!(root.starts_with("     ○ Idle · "));
        let wide = render(&browser, &row, 60);
        assert!(wide.starts_with("   └─   ○ Idle · "));
        assert!(wide.ends_with("⑂ fix/界    —"));
        assert_eq!(wide.width(), 60);
        let project = "界".repeat(30);
        for width in [49, 50, 60] {
            let heading = open_session_heading(project.clone(), width).to_string();
            let session = render(&browser, &row, width);
            if width == 49 {
                assert_eq!(heading, ellipsize(project.clone(), width));
                assert!(!session.contains("fix/界"));
            } else {
                assert!(heading.ends_with("Worktree"));
                assert!(heading.contains('…'));
                let (through_branch, _) = session.split_once("    —").unwrap();
                assert!(through_branch.ends_with("⑂ fix/界"));
                assert_eq!(heading.width(), through_branch.width());
            }
        }
        row.inherits_worktree = true;
        let inherited = render(&browser, &row, 60);
        assert!(!inherited.contains("fix/界"));
        assert!(!inherited.contains('⑂'));
        assert_eq!(inherited.width(), wide.width());
        assert!(inherited.ends_with("    —"));
        row.inherits_worktree = false;
        let narrow = render(&browser, &row, 42);
        assert!(!narrow.contains("fix/界"));
        assert!(!narrow.contains('⑂'));
        assert!(narrow.ends_with("    —"));
        assert_eq!(narrow.width(), 42);
        browser
            .repositories
            .get_mut(Path::new(id))
            .unwrap()
            .worktrees[1]
            .branch = Some("refs/heads/very-long-branch-name".into());
        assert!(render(&browser, &row, 60).ends_with(" ⑂ very-long-bra…    —"));

        row.status = RuntimeStatus::Unknown;
        assert!(render(&browser, &row, 42).starts_with("   └─     Open · "));
        row.is_open = false;
        assert!(render(&browser, &row, 42).starts_with("   └─     Status unknown · "));
    }

    #[tokio::test]
    async fn preview_uses_background_checkout_and_preserves_folder_selection() {
        let folder = tempfile::tempdir().unwrap();
        let checkout = folder.path();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(checkout)
                .status()
                .unwrap()
                .success()
        );
        std::fs::create_dir(checkout.join(".aiproj")).unwrap();
        std::fs::write(
            checkout.join(".aiproj/launcher"),
            "command = ['background-preview']\n",
        )
        .unwrap();
        let mut browser = entry_fixture(1, 1);
        let selected = browser.selected.clone();
        assert_ne!(browser.folder, FolderFilter::Path(checkout.to_owned()));
        let mut view = folder_view();
        view.terminals
            .get_mut()
            .launch(
                &crate::domain::LaunchCommand {
                    executable: "/bin/sleep".into(),
                    args: vec!["30".into()],
                    cwd: checkout.to_owned(),
                    env: vec![],
                },
                None,
                "Background".into(),
            )
            .unwrap();
        let tab = view.context();
        press(&mut browser, &mut view, KeyCode::F(5));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !view.checkout_preview.checkout_dialog() {
                view.checkout_preview.update(true).await;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let mut screen = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        screen.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let snapshot: String = screen
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(snapshot.contains("background-preview"), "{snapshot}");
        view.checkout_preview.input(Event::Key(KeyCode::Esc.into()));
        assert!(view.drawer_open);
        assert_eq!(view.context(), tab);
        assert_eq!(browser.selected, selected);
    }

    #[tokio::test]
    async fn terminal_dialogs_dim_the_agent_and_leave_its_cursor_inactive() {
        let folder = tempfile::tempdir().unwrap();
        let browser = Browser::new(vec![]);
        let mut view = View {
            terminal_background: Some([0, 0, 0]),
            ..View::default()
        };
        let area = Rect::new(0, 0, 120, 40);
        {
            let mut terminals = view.terminals.borrow_mut();
            terminals.area = area;
            terminals
                .launch(
                    &crate::domain::LaunchCommand {
                        executable: "/bin/sh".into(),
                        args: vec![
                            "-c".into(),
                            "printf '\\033[31;44mAgent backdrop\\033[0m'; exec sleep 30".into(),
                        ],
                        cwd: folder.path().into(),
                        env: vec![],
                    },
                    None,
                    "Agent session".into(),
                )
                .unwrap();
        };
        let mut terminal =
            Terminal::new(ratatui::backend::TestBackend::new(area.width, area.height)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            view.terminals.borrow_mut().poll();
            terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
            let text: String = terminal.backend().buffer().content[..usize::from(area.width)]
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            if text.starts_with("Agent backdrop") {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        terminal.backend_mut().assert_cursor_position((14, 0));
        let original = terminal.backend().buffer()[(0, 0)].clone();
        assert_eq!(
            (original.fg, original.bg),
            (Color::Indexed(1), Color::Indexed(4))
        );

        view.open_sessions = Some(OpenSessionPicker::default());
        let mut assert_overlay = |view: &View, title| {
            terminal.set_cursor_position((1, 1)).unwrap();
            terminal.draw(|frame| draw(frame, &browser, view)).unwrap();
            terminal.backend_mut().assert_cursor_position((1, 1));
            assert_eq!(
                view.terminals.borrow().area,
                Rect {
                    height: area.height - 1,
                    ..area
                }
            );
            let buffer = terminal.backend().buffer();
            let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
            assert!(text.contains(title));
            assert!(text.starts_with("Agent backdrop"));
            assert_eq!(buffer[(0, 0)].fg, Color::Rgb(35, 35, 35));
            assert_eq!(buffer[(0, 0)].bg, Color::Reset);
            assert!(buffer.content.iter().any(|cell| cell.fg == Color::Cyan));
        };
        assert_overlay(&view, "Activity panel");
        view.open_sessions = None;
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        assert_eq!(terminal.backend().buffer()[(0, 0)], original);
        terminal.backend_mut().assert_cursor_position((14, 0));
    }

    #[test]
    fn browser_paging_uses_the_rendered_pane_height() {
        let mut browser = entry_fixture(20, 1);
        let mut view = folder_view();
        let path = (0..20).fold(std::path::PathBuf::from("/"), |path, i| {
            path.join(format!("node{i:02}"))
        });
        browser.open_folder(path);
        let rows = browser.folder_rows();
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 9)).unwrap();
        terminal
            .draw(|frame| draw_pane(frame, frame.area(), 0, &browser, &view))
            .unwrap();
        press(&mut browser, &mut view, KeyCode::Home);
        let first_path = rows
            .iter()
            .position(|row| matches!(row.filter, FolderFilter::Path(_)))
            .unwrap();
        assert_eq!(browser.folder, rows[first_path].filter);
        press(&mut browser, &mut view, KeyCode::PageDown);
        assert_eq!(browser.folder, rows[first_path + 8].filter);
        press(&mut browser, &mut view, KeyCode::End);
        assert_eq!(browser.folder, rows.last().unwrap().filter);
        press(&mut browser, &mut view, KeyCode::PageUp);
        assert_eq!(browser.folder, rows[rows.len() - 9].filter);

        browser.open_folder("/tmp".into());
        let mut view = View::default();
        let sessions: Vec<_> = browser
            .visible()
            .iter()
            .map(|session| session.key.clone())
            .collect();
        for (height, step) in [(9, 2), (11, 3), (15, 4)] {
            terminal.backend_mut().resize(100, height);
            terminal.resize(Rect::new(0, 0, 100, height)).unwrap();
            terminal
                .draw(|frame| draw_pane(frame, frame.area(), 1, &browser, &view))
                .unwrap();
            press(&mut browser, &mut view, KeyCode::Home);
            assert_eq!(browser.selected.as_ref(), sessions.first());
            press(&mut browser, &mut view, KeyCode::PageDown);
            assert_eq!(browser.selected.as_ref(), Some(&sessions[step]));
            press(&mut browser, &mut view, KeyCode::PageDown);
            assert_eq!(browser.selected.as_ref(), Some(&sessions[step * 2]));
            press(&mut browser, &mut view, KeyCode::PageUp);
            assert_eq!(browser.selected.as_ref(), Some(&sessions[step]));
        }
        for _ in 0..sessions.len() {
            press(&mut browser, &mut view, KeyCode::PageDown);
        }
        assert!(view.session_create_selected(&browser));
        for _ in 0..sessions.len() {
            press(&mut browser, &mut view, KeyCode::PageUp);
        }
        assert!(!view.session_create_selected(&browser));
        assert_eq!(browser.selected.as_ref(), sessions.first());

        browser.open_folder("/empty".into());
        press(&mut browser, &mut view, KeyCode::PageUp);
        assert!(browser.selected.is_none());
    }

    #[tokio::test]
    async fn sessions_worktree_uses_checkout_branch_and_suppresses_stale_glyphs() {
        use crate::git::BranchStatus;
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, _) = fixture().await;
        let id = Path::new("/repo/.git");
        let cwd = Path::new("/worktree/src");
        let key = add_session(
            &mut browser,
            "Topic",
            "/worktree/src",
            "/worktree",
            "/repo/.git",
            RuntimeStatus::Idle,
            1,
        );
        let mut session = browser.saved_session(&key).unwrap();
        let view = View::default();
        for (status, glyph, style) in [
            (
                BranchStatus::Open,
                "⑂",
                Style::default().fg(crate::activity_animation::LAVENDER),
            ),
            (BranchStatus::Merged, "⑃", Style::default()),
            (
                BranchStatus::Default,
                "⑃",
                Style::default().fg(Color::Red).add_modifier(Modifier::DIM),
            ),
        ] {
            let tree = &mut browser.repositories.get_mut(id).unwrap().worktrees[1];
            tree.branch = Some("refs/heads/feature".into());
            tree.branch_status = Some(status);
            let line = sessions_worktree(&browser, &view, session.cwd.as_deref());
            assert_eq!(line.to_string(), format!("{glyph} feature"));
            assert_eq!(line.spans[0].style, style);
            assert!(
                line.spans[1..]
                    .iter()
                    .all(|span| span.style == Style::default())
            );
        }
        browser
            .folders
            .insert(cwd.into(), crate::domain::FolderStatus::Unlinked);
        assert_eq!(
            sessions_worktree(&browser, &view, session.cwd.as_deref()).to_string(),
            "feature"
        );
        browser.folders.remove(cwd);
        browser
            .repository_errors
            .insert(id.into(), "unavailable".into());
        assert_eq!(
            sessions_worktree(&browser, &view, session.cwd.as_deref()).to_string(),
            "feature"
        );
        browser.repositories.get_mut(id).unwrap().worktrees[1].branch = None;
        assert_eq!(
            sessions_worktree(&browser, &view, session.cwd.as_deref()).to_string(),
            "worktree"
        );
        session.cwd = Some("/plain".into());
        assert_eq!(
            sessions_worktree(&browser, &view, session.cwd.as_deref()).to_string(),
            "plain"
        );
        session.cwd = None;
        assert_eq!(
            sessions_worktree(&browser, &view, session.cwd.as_deref()).to_string(),
            ""
        );
    }

    #[tokio::test]
    async fn compact_search_keeps_the_conversation_title_and_status() {
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, _) = fixture().await;
        add_session(
            &mut browser,
            "Compact result",
            "/worktree/src",
            "/worktree",
            "/repo/.git",
            RuntimeStatus::Idle,
            1,
        );
        let branch = "feature/session-layout-improvements";
        browser
            .repositories
            .get_mut(Path::new("/repo/.git"))
            .unwrap()
            .worktrees[1]
            .branch = Some(format!("refs/heads/{branch}"));
        browser.open_folder("/worktree".into());
        let view = View {
            search_control: 0,
            ..Default::default()
        };
        for width in [100_u16, 55, 38, 24] {
            let mut display = Terminal::new(ratatui::backend::TestBackend::new(width, 6)).unwrap();
            display
                .draw(|frame| {
                    draw_workspace_sessions(
                        frame,
                        frame.area(),
                        &browser,
                        &view,
                        &mut Default::default(),
                    )
                })
                .unwrap();
            let rows: Vec<String> = display
                .backend()
                .buffer()
                .content
                .chunks(width.into())
                .map(|row| row.iter().map(|cell| cell.symbol()).collect())
                .collect();
            assert!(
                rows[0].starts_with("Search: ") && rows[0].contains("[ ] Deep"),
                "{rows:?}"
            );
            assert!(rows[1].contains("Idle · Compact"), "{rows:?}");
            assert_eq!(rows[1].contains(branch), width == 100, "{rows:?}");
            assert_eq!(rows[1].contains("feature/"), width >= 55, "{rows:?}");
            assert_eq!(!view.search_repositories.borrow().is_empty(), width >= 55);
            view.search_repositories.borrow_mut().clear();
            assert_eq!(
                view.search_page.borrow().height,
                if width < 34 { 3 } else { 4 }
            );
            if width >= 38 {
                assert!(
                    rows[5]
                        .trim_end()
                        .ends_with("[ New session ]  [ New worktree ]")
                );
            }
        }
    }

    #[test]
    fn search_displays_last_activity_in_an_aligned_age_column() {
        let mut browser = entry_fixture(3, 1);
        let mut sessions = browser.search_results("");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        sessions[0].updated_at = now - 3 * 3_600 - 30;
        sessions[1].updated_at = 0;
        sessions[2].updated_at = now - 8 * 60 - 30;
        sessions[2].title.push_str(&" Long title".repeat(20));
        browser.begin_refresh();
        browser.apply(crate::browser::Update::Page {
            generation: 2,
            source: 0,
            sessions,
            warnings: vec![],
        });
        browser.apply(crate::browser::Update::Finished {
            generation: 2,
            source: 0,
            error: None,
        });
        let view = View::default();
        let width = 40;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(width, 24)).unwrap();
        terminal
            .draw(|frame| draw_search(frame, &browser, &view, &mut mouse::HitMap::default()))
            .unwrap();
        let rows: Vec<String> = terminal
            .backend()
            .buffer()
            .content
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect();
        let header = rows.iter().position(|row| row.contains("Age")).unwrap();
        let column = rows[header].chars().position(|c| c == 'A').unwrap() + 2;
        let mut matches = rows[header + 1..]
            .iter()
            .filter(|row| row.contains("Session"));
        for (title, age) in [("Session 2", "8m"), ("Session 0", "3h"), ("Session 1", "—")] {
            let row = matches.next().unwrap_or_else(|| panic!("{rows:#?}"));
            assert!(row.contains(title), "{row}");
            let actual: String = row
                .chars()
                .skip(column + 1 - age.chars().count())
                .take(age.chars().count())
                .collect();
            assert_eq!(actual, age, "{row}");
        }
        assert!(view.search_age_deadline.get().is_some());
    }

    #[test]
    fn search_paging_and_endpoints_track_result_selection() {
        let mut browser = entry_fixture(20, 1);
        let mut view = View {
            editing: true,
            ..View::default()
        };
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| draw_search(frame, &browser, &view, &mut mouse::HitMap::default()))
            .unwrap();
        let results: Vec<_> = browser
            .search_results("")
            .iter()
            .map(|session| session.key.clone())
            .collect();
        press(&mut browser, &mut view, KeyCode::PageDown);
        let selected = results
            .iter()
            .position(|key| Some(key) == view.search_selected.as_ref())
            .unwrap();
        assert!(selected > 1 && selected < results.len() - 1);
        press(&mut browser, &mut view, KeyCode::PageUp);
        assert_eq!(view.search_selected.as_ref(), results.first());
        press(&mut browser, &mut view, KeyCode::End);
        assert_eq!(view.search_selected.as_ref(), results.last());
        press(&mut browser, &mut view, KeyCode::Home);
        assert_eq!(view.search_selected.as_ref(), results.first());

        view.search_query = "no matching session".into();
        press(&mut browser, &mut view, KeyCode::PageDown);
        assert!(view.search_selected.is_none());
        let mut browser = entry_fixture(1, 1);
        view.search_query.clear();
        let only = browser.search_results("")[0].key.clone();
        for code in [
            KeyCode::PageDown,
            KeyCode::PageUp,
            KeyCode::End,
            KeyCode::Home,
        ] {
            press(&mut browser, &mut view, code);
            assert_eq!(view.search_selected.as_ref(), Some(&only));
        }
    }

    #[tokio::test]
    async fn git_working_changes_nodes_are_selectable_below_their_headings() {
        use crate::git::{Directory, Head, RefKind, RefLabel, Worktree};
        use crate::git_discovery::Outcome;
        use crate::git_sessions::tests::{add_session, fixture};
        use crate::worktree_status::Counts;

        let (mut browser, mut history) = fixture().await;
        browser.folder = FolderFilter::Path("/repo".into());
        browser.apply_ownership(
            browser.git_generation,
            "/repo".into(),
            Outcome::Repository {
                repository: Directory {
                    common_dir: "/repo/.git".into(),
                    git_dir: "/repo/.git".into(),
                },
                root: Some("/repo".into()),
            },
        );
        history.checkout(Some("/repo".into()), false).await;
        history.head = Some(Head {
            oid: Some("head".into()),
            branch: Some("main".into()),
        });
        let repo = browser
            .repositories
            .get_mut(Path::new("/repo/.git"))
            .unwrap();
        repo.worktrees[1].head = Some("older".into());
        let detached = Worktree {
            path: "/detached".into(),
            branch: None,
            ..repo.worktrees[1].clone()
        };
        repo.worktrees.push(detached);
        for (path, files) in [("/repo", 1), ("/worktree", 2), ("/detached", 1)] {
            browser.worktree_status.insert(
                path.into(),
                Ok(Counts {
                    files,
                    modified: files,
                    ..Counts::default()
                }),
            );
        }

        history.set_references(std::collections::BTreeMap::from([(
            "older".into(),
            vec![RefLabel {
                kind: RefKind::Local,
                name: "feature".into(),
            }],
        )]));
        add_session(
            &mut browser,
            "Waiting session",
            "/worktree",
            "/worktree",
            "/repo/.git",
            RuntimeStatus::Waiting {
                approval: false,
                input: true,
            },
            1,
        );
        let mut view = View {
            history,
            git_focus: true,
            drawer_open: true,
            drawer_git: true,
            dialog_area: true,
            ..View::default()
        };
        seed_workspace(&browser, &mut view);
        let folder = browser.folder.clone();
        assert_eq!(selected_commit(&browser, &view).unwrap().1, "head");
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(
            selected_working_changes(&browser, &view).as_deref(),
            Some(Path::new("/repo"))
        );
        assert!(selected_commit(&browser, &view).is_none());
        assert!(worktree_unavailable(&browser, &view).is_some());
        press(&mut browser, &mut view, KeyCode::Enter);
        assert!(view.worktree_picker.is_none());
        assert!(view.working_changes_dialog.is_some());
        press(&mut browser, &mut view, KeyCode::Esc);
        press(&mut browser, &mut view, KeyCode::Char('f'));
        assert_eq!(selected_commit(&browser, &view).unwrap().1, "head");
        press(&mut browser, &mut view, KeyCode::End);
        assert_eq!(
            selected_working_changes(&browser, &view).as_deref(),
            Some(Path::new("/detached"))
        );

        for height in [18, 32] {
            let mut terminal =
                Terminal::new(ratatui::backend::TestBackend::new(120, height)).unwrap();
            let mut hits = mouse::HitMap::default();
            terminal
                .draw(|frame| draw_frame(frame, &browser, &view, &mut hits))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let rendered: Vec<String> = buffer
                .content
                .chunks(usize::from(buffer.area.width))
                .map(|row| row.iter().map(|cell| cell.symbol()).collect())
                .collect();
            let row = rendered
                .iter()
                .position(|line| line.contains("Working changes · worktree · 2 files"))
                .unwrap();
            assert!(rendered[row - 2].contains("older"));
            assert!(rendered[row - 1].contains("[feature]"));
            assert!(rendered[row + 1].contains("Waiting session"));
            let detached_row = rendered
                .iter()
                .position(|line| line.contains("Working changes · detached · 1 file"))
                .unwrap();
            assert!(rendered[detached_row - 1].contains("[Detached HEAD] /detached"));
            let label_col = unicode_width::UnicodeWidthStr::width(
                rendered[row].split_once("Working changes").unwrap().0,
            ) as u16;
            assert_eq!(
                buffer[(label_col, row as u16)].fg,
                Color::Rgb(143, 188, 230)
            );
            assert!(
                buffer
                    .content
                    .chunks_exact(usize::from(buffer.area.width))
                    .nth(row + 1)
                    .unwrap()
                    .iter()
                    .any(|cell| cell.fg == WAITING_COLOR)
            );
            let prefix = rendered[row].split_once("○").unwrap().0;
            let col = unicode_width::UnicodeWidthStr::width(prefix) as u16;

            let mut pointer = mouse::Router::default();
            pointer.publish(hits, &mut view);
            pointer.dispatch(
                event::MouseEvent {
                    kind: event::MouseEventKind::Down(event::MouseButton::Left),
                    column: col,
                    row: row as u16,
                    modifiers: KeyModifiers::NONE,
                },
                &mut browser,
                &mut view,
            );
            assert_eq!(
                selected_working_changes(&browser, &view).as_deref(),
                Some(Path::new("/worktree"))
            );
            assert_eq!(browser.folder, folder);
        }
        let mut presentation = view.git_sessions.borrow_mut();
        presentation.width = Some(10);
        presentation.sync(&browser, &view.history);
        let selected = presentation.selected;
        let crate::git_sessions::Row::WorkingChanges { heading_rows, .. } =
            presentation.rows[selected]
        else {
            panic!("expected the working changes selection")
        };
        assert!(heading_rows > 1);
        presentation.top = selected;
        assert_eq!(
            presentation.range(heading_rows + 1),
            selected - heading_rows..selected + 1
        );
    }

    #[tokio::test]
    async fn git_page_keys_use_the_rendered_height() {
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, history) = fixture().await;
        select_git_fixture(&mut browser, "/repo/.git");
        for i in 0..24 {
            add_session(
                &mut browser,
                &format!("session-{i}"),
                "/worktree",
                "/worktree",
                "/repo/.git",
                crate::domain::RuntimeStatus::Idle,
                i,
            );
        }
        let mut view = View {
            history,
            git_focus: true,
            drawer_open: true,
            drawer_git: true,
            dialog_area: true,
            ..View::default()
        };
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 10)).unwrap();
        // The shared frame leaves one content row for the history heading.
        for height in [18, 12] {
            terminal.backend_mut().resize(100, height);
            terminal.resize(Rect::new(0, 0, 100, height)).unwrap();
            terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
            let step = view.history.page.get();
            press(&mut browser, &mut view, KeyCode::PageDown);
            assert_eq!(view.git_sessions.borrow().selected, step);
            assert!(view.git_sessions.borrow().session().is_some());
            press(&mut browser, &mut view, KeyCode::PageUp);
            assert_eq!(view.history.selected, 0);
            assert_eq!(view.git_sessions.borrow().selected, 0);
        }
        press(&mut browser, &mut view, KeyCode::End);
        assert_eq!(view.history.selected, 1);
        assert_eq!(
            view.git_sessions.borrow().selected,
            view.git_sessions.borrow().rows.len() - 1
        );
        press(&mut browser, &mut view, KeyCode::Home);
        assert_eq!(view.history.selected, 0);
        assert_eq!(view.git_sessions.borrow().selected, 0);
    }

    #[test]
    fn folder_preview_waits_for_release_or_quiet_and_prioritizes_queued_input() {
        let start = std::time::Instant::now();
        let mut navigation = FolderNavigation::default();
        let press = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        navigation.observe(press, true, start);
        assert!(!navigation.ready(start + Duration::from_millis(74), false));
        assert!(navigation.ready(start + Duration::from_millis(75), false));
        // Simulate slow work: the timer expired, but queued keys must be read first.
        assert!(!navigation.ready(start + Duration::from_secs(1), true));
        let repeat =
            KeyEvent::new_with_kind(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Repeat);
        for millis in (30..=300).step_by(30) {
            let now = start + Duration::from_millis(millis);
            navigation.observe(repeat, true, now);
            assert!(!navigation.ready(now, false));
        }
        let released = start + Duration::from_millis(310);
        navigation.observe(
            KeyEvent::new_with_kind(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Release),
            true,
            released,
        );
        assert!(navigation.ready(released, false));
        navigation.finish();
        assert!(!navigation.pending());
        assert!(!navigation.ready(released + Duration::from_secs(1), false));
    }

    #[test]
    fn folder_preview_handles_reversal_actions_and_non_folder_navigation() {
        let now = std::time::Instant::now();
        let mut navigation = FolderNavigation::default();
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        navigation.observe(down, false, now);
        assert!(!navigation.pending());
        navigation.observe(down, true, now);
        navigation.observe(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), true, now);
        navigation.observe(
            KeyEvent::new_with_kind(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Release),
            true,
            now,
        );
        assert!(!navigation.ready(now, false));
        for code in [KeyCode::Enter, KeyCode::Tab, KeyCode::Right] {
            navigation.observe(down, true, now);
            navigation.observe(KeyEvent::new(code, KeyModifiers::NONE), true, now);
            assert!(navigation.ready(now, false));
        }
    }

    #[tokio::test]
    async fn deferred_folder_preview_hides_and_blocks_old_git_selection() {
        let (mut browser, mut view) = navigation_fixture(&["selected-oid"]).await;
        view.folder_navigation.observe(
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            true,
            std::time::Instant::now(),
        );
        let original = browser.folder.clone();
        for command in [
            Command::GitSelectWorktree,
            Command::CommitInfo,
            Command::CreateWorktree,
        ] {
            assert_eq!(
                execute_command(command, &mut browser, &mut view),
                Action::Continue
            );
        }
        assert_eq!(browser.folder, original);
        assert!(
            view.commit_info.is_none()
                && view.worktree_create.is_none()
                && view.worktree_picker.is_none()
        );
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(180, 40)).unwrap();
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(!text.contains("Loading Git preview"));
        assert!(!text.contains("selected-oid"));
    }

    #[tokio::test]
    async fn git_panel_follows_the_active_worktree_only_on_entry() {
        let (mut browser, mut view) = navigation_fixture(&["main", "feature"]).await;
        view.workspace.active = Some(crate::workspace::Workspace::for_test(
            "/project".into(),
            Some("/project/.git".into()),
        ));
        let linked = "/elsewhere/worktree-1";
        let terminal = "/elsewhere/worktree-1/src";
        for (folder, root, common) in [
            ("/project", "/project", "/project/.git"),
            (terminal, linked, "/project/.git"),
            ("/other", "/other", "/other/.git"),
        ] {
            browser.apply_ownership(
                browser.git_generation,
                folder.into(),
                crate::git_discovery::Outcome::Repository {
                    repository: crate::git::Directory {
                        common_dir: common.into(),
                        git_dir: Path::new(root).join(".git"),
                    },
                    root: Some(root.into()),
                },
            );
        }
        let terminal = Path::new(terminal);
        let mut location = GitLocation::default();
        location.sync(&browser, &mut view, Some(terminal)).await;
        assert_eq!(location.folder.as_deref(), Some(terminal));
        assert!(view.history.following);

        view.history.following = false;
        location.sync(&browser, &mut view, Some(terminal)).await;
        assert!(!view.history.following);
        view.toggle_drawer();
        location.sync(&browser, &mut view, Some(terminal)).await;
        view.toggle_drawer();
        location.sync(&browser, &mut view, Some(terminal)).await;
        assert!(view.history.following);

        location
            .sync(&browser, &mut view, Some(Path::new("/other")))
            .await;
        assert_eq!(location.folder.as_deref(), Some(Path::new("/project")));
    }

    #[tokio::test]
    async fn git_panel_waits_for_selected_folder_ownership() {
        use crate::git_discovery::{Outcome, Ownership};
        for (width, height) in [(180, 40), (80, 24), (80, 10)] {
            let (mut browser, mut view) = navigation_fixture(&["selected-oid"]).await;
            let folder = std::path::PathBuf::from("/plain");
            browser.folder = FolderFilter::Path(folder.clone());
            let mut terminal =
                Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            let mut render = |browser: &Browser, view: &View| {
                terminal.draw(|frame| draw(frame, browser, view)).unwrap();
                terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
            };
            for pending in [true, false] {
                if pending {
                    view.folder_navigation.observe(
                        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
                        true,
                        std::time::Instant::now(),
                    );
                } else {
                    view.folder_navigation.finish();
                }
                // Old history must not reserve space for an unknown or non-Git folder.
                for outcome in [
                    None,
                    Some(Outcome::NotRepository),
                    Some(Outcome::Unavailable("offline".into())),
                ] {
                    browser.ownership.insert(
                        folder.clone(),
                        Ownership {
                            generation: browser.git_generation,
                            outcome,
                            previous: None,
                        },
                    );
                    assert!(selected_git_repository(&browser).is_none());
                    let screen = render(&browser, &view);
                    assert!(!screen.contains("Loading Git preview"));
                    assert!(!screen.contains("Selected commit"));
                    let panels = panel_layout(
                        Rect::new(0, 0, width, height),
                        height,
                        &view,
                        &browser,
                        selected_git_repository(&browser).is_some(),
                    );
                    assert!(panels.git.is_some());
                    assert!(screen.contains("No Git repository"));
                }
            }
            // Confirmation shows the preview, never commits from the previous repository.
            let repository = Outcome::Repository {
                repository: crate::git::Directory {
                    common_dir: "/another/.git".into(),
                    git_dir: "/another/.git".into(),
                },
                root: Some(folder.clone()),
            };
            browser.apply_ownership(browser.git_generation, folder.clone(), repository.clone());
            let screen = render(&browser, &view);
            assert!(screen.contains("Loading Git preview"));
            assert!(!screen.contains("Selected commit"));
            // Refresh retains effective ownership, including transient discovery failures.
            browser.invalidate_git();
            assert!(render(&browser, &view).contains("Loading Git preview"));
            browser.apply_ownership(
                browser.git_generation,
                folder.clone(),
                Outcome::Unavailable("offline".into()),
            );
            assert!(render(&browser, &view).contains("Loading Git preview"));
            // Returning to a confirmed matching repository exposes its history.
            browser.apply_ownership(
                browser.git_generation,
                folder.clone(),
                Outcome::Repository {
                    repository: crate::git::Directory {
                        common_dir: "/project/.git".into(),
                        git_dir: "/project/.git".into(),
                    },
                    root: Some(folder.clone()),
                },
            );
            assert!(render(&browser, &view).contains("Selected commit"));
            view.folder_navigation.observe(
                KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
                true,
                std::time::Instant::now(),
            );
            let screen = render(&browser, &view);
            assert!(screen.contains("Selected commit"));
            assert!(!screen.contains("Loading Git preview"));
            browser.apply_ownership(
                browser.git_generation,
                folder.clone(),
                Outcome::NotRepository,
            );
            assert!(!render(&browser, &view).contains("Loading Git preview"));
            browser.folder = FolderFilter::Path("/unseen".into());
            assert!(!render(&browser, &view).contains("Loading Git preview"));
        }
    }

    #[tokio::test]
    async fn git_navigation_retains_original_snapshot_until_ready() {
        let (mut browser, mut view) = navigation_fixture(&["selected-oid"]).await;
        select_git_fixture(&mut browser, "/project/.git");
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(180, 40)).unwrap();
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let original = view.git_preview.borrow().clone().unwrap();
        view.folder_navigation.observe(
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            true,
            std::time::Instant::now(),
        );
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        assert_eq!(*view.git_preview.borrow(), Some(original.clone()));
        // Loading continues after debounce, including within the same repository.
        view.folder_navigation.finish();
        view.git_navigation_loading = true;
        view.history.rows[0].subject = "Destination commit".into();
        for (width, height) in [(180, 40), (80, 24), (80, 10), (200, 50)] {
            terminal.backend_mut().resize(width, height);
            terminal.resize(Rect::new(0, 0, width, height)).unwrap();
            terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
            let buffer = terminal.backend().buffer();
            let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
            assert!(text.contains("Selected commit"));
            assert!(!text.contains("Destination commit"));
            assert!(!text.contains("Loading Git"));
            let body = workspace_content(Rect::new(0, 0, width, height));
            let panels = panel_layout(body, height, &view, &browser, true);
            let inner =
                git_pane_header("Git Worktrees", view.git_focus && !view.git_details_focused)
                    .inner(panels.git.unwrap());
            for y in 0..inner.height.min(original.1.area.height) {
                for x in 0..inner.width.min(original.1.area.width) {
                    // Preserve symbols and all styling, including colored graph
                    // spans, backgrounds, and the previous selection highlight.
                    assert_eq!(buffer[(inner.x + x, inner.y + y)], original.1[(x, y)]);
                }
            }
            assert_eq!(*view.git_preview.borrow(), Some(original.clone()));
        }
        for command in [
            Command::GitSelectWorktree,
            Command::CommitInfo,
            Command::CreateWorktree,
            Command::GitDown,
        ] {
            assert_eq!(
                execute_command(command, &mut browser, &mut view),
                Action::Continue
            );
        }
        assert!(
            view.commit_info.is_none()
                && view.worktree_create.is_none()
                && view.worktree_picker.is_none()
        );
        assert!(selected_commit(&browser, &view).is_none());
        assert!(selected_git_session(&browser, &view).is_none());
        // A fast move to another repository and back must not recapture intermediate rows.
        select_git_fixture(&mut browser, "/other/.git");
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(screen.contains("Loading Git preview"));
        assert!(!screen.contains("Selected commit"));
        assert_eq!(*view.git_preview.borrow(), Some(original.clone()));
        select_git_fixture(&mut browser, "/project/.git");
        view.git_navigation_loading = false;
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("Destination commit"));
        assert!(!text.contains("Selected commit"));
        // Failure replaces the stale preview and cannot enable actions on old rows.
        view.git_navigation_loading = true;
        view.history.error = Some("destination unavailable".into());
        finish_git_navigation(&mut view);
        assert!(!view.git_navigation_loading && view.git_navigation_error);
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("destination unavailable"));
        assert!(!text.contains("Destination commit"));
        assert!(selected_commit(&browser, &view).is_none());
    }

    #[tokio::test]
    async fn cached_preview_preserves_sessions_and_crops_wide_characters() {
        let (mut browser, history) = crate::git_sessions::tests::fixture().await;
        crate::git_sessions::tests::add_session(
            &mut browser,
            "Previous session 界",
            "/worktree",
            "/worktree",
            "/repo/.git",
            crate::domain::RuntimeStatus::Idle,
            1,
        );
        select_git_fixture(&mut browser, "/repo/.git");
        let mut view = View {
            history,
            ..folder_view()
        };
        view.show_workspace_tab(2);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(180, 40)).unwrap();
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let snapshot = view.git_preview.borrow().clone().unwrap();
        assert!(
            snapshot
                .1
                .content
                .iter()
                .map(|c| c.symbol())
                .collect::<String>()
                .contains("Previous session 界")
        );
        view.git_navigation_loading = true;
        view.history.rows.clear();
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        assert!(
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect::<String>()
                .contains("Previous session 界")
        );
        // Clip a wide character at the right edge of the cached body.
        let mut narrow = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 4, 1));
        narrow[(2, 0)].set_symbol("界");
        *view.git_preview.borrow_mut() = Some((browser.folder.clone(), narrow));
        terminal
            .draw(|frame| draw_git_preview(frame, Rect::new(0, 0, 3, 3), &view, &browser.folder))
            .unwrap();
        assert!(
            !terminal
                .backend()
                .buffer()
                .content
                .iter()
                .any(|c| c.symbol() == "界")
        );
    }

    #[test]
    fn folder_navigation_reuses_displayed_rows_and_release_keeps_selection() {
        let mut browser = entry_fixture(3, 1);
        let mut view = folder_view();
        let folders = browser.folder_rows();
        let rows = view.folder_rows(&browser);
        browser.folder = folders[0].filter.clone();
        view.folder_rows_snapshot = Some(rows.clone());
        assert!(std::rc::Rc::ptr_eq(&rows, &view.folder_rows(&browser)));
        press(&mut browser, &mut view, KeyCode::Down);
        let first_path = folders
            .iter()
            .find(|row| matches!(row.filter, FolderFilter::Path(_)))
            .unwrap();
        assert_eq!(browser.folder, first_path.filter);
        let selected = browser.folder.clone();
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new_with_kind(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Release),
        );
        assert_eq!(browser.folder, selected);
        // The next frame discards the snapshot before any model updates.
        view.folder_rows_snapshot = None;
        browser.open_folder("/new/tree/leaf".into());
        browser.include_archived = true;
        let next = view.folder_rows(&browser);
        assert!(!std::rc::Rc::ptr_eq(&rows, &next));
        assert!(
            next.iter()
                .any(|row| matches!(row, FolderPaneRow::Folder(row)
                    if row.filter == FolderFilter::Path("/new/tree/leaf".into())))
        );
    }

    #[test]
    fn browser_panes_reuse_rows_until_model_inputs_change() {
        let mut browser = entry_fixture(3, 1);
        browser.enable_view_cache();
        let mut view = View::default();
        let folders = view.folder_rows(&browser);
        let sessions = view.session_rows(&browser);
        select_session_choice(&mut browser, &mut view, |current, _| current + 1);
        assert!(std::rc::Rc::ptr_eq(&folders, &view.folder_rows(&browser)));
        assert!(std::rc::Rc::ptr_eq(&sessions, &view.session_rows(&browser)));

        let selected = browser.selected.clone().unwrap();
        browser.mark_session_archived(&selected);
        let current = view.session_rows(&browser);
        assert_eq!(current.visible.len(), 2);
        assert!(!std::rc::Rc::ptr_eq(&folders, &view.folder_rows(&browser)));
        browser.include_archived = true;
        assert_eq!(view.session_rows(&browser).visible.len(), 3);

        let folders = view.folder_rows(&browser);
        browser.apply(crate::browser::Update::Folder {
            generation: browser.generation,
            path: "/tmp".into(),
            status: crate::domain::FolderStatus::Unlinked,
        });
        let changed = view.folder_rows(&browser);
        assert!(!std::rc::Rc::ptr_eq(&folders, &changed));
        assert!(
            changed
                .iter()
                .any(|row| matches!(row, FolderPaneRow::Folder(row)
            if row.filter == FolderFilter::Unlinked && row.count == 3))
        );
    }

    pub(super) fn launch_folder_terminal(view: &View, folder: &Path, title: &str) -> u64 {
        let mut terminals = view.terminals.borrow_mut();
        terminals
            .launch(
                &crate::domain::LaunchCommand {
                    executable: "/bin/sh".into(),
                    args: vec!["-c".into(), "exec sleep 30".into()],
                    cwd: folder.into(),
                    env: vec![],
                },
                None,
                title.into(),
            )
            .unwrap();
        terminals.active.unwrap()
    }

    #[test]
    fn folder_terminal_rows_follow_the_visible_worktree_hierarchy() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main");
        let linked = temp.path().join("linked");
        let nested = linked.join("src");
        let unrelated = temp.path().join("unrelated");
        for folder in [&main, &nested, &unrelated] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let checkout = |path, branch: &str| crate::git::Worktree {
            path,
            head: None,
            branch: Some(format!("refs/heads/{branch}")),
            bare: false,
            locked: false,
            branch_status: None,
            prunable: false,
        };
        let mut browser = Browser::new(vec![crate::browser::SourceSpec::Fixture(main.clone())]);
        browser.open_folder(main.clone());
        browser.install_repository(crate::git::Repository {
            remote_name: Some("project".into()),
            common_dir: main.join(".git"),
            git_dir: main.join(".git"),
            worktrees: vec![
                checkout(main.clone(), "main"),
                checkout(linked.clone(), "feature"),
            ],
        });
        browser.expanded.insert(linked.clone());
        let view = folder_view();
        launch_folder_terminal(&view, &main, "Main process");
        launch_folder_terminal(&view, &nested, "Nested process");
        launch_folder_terminal(&view, &unrelated, "Unrelated process");
        assert!(view.sync_terminal_folders(&mut browser));
        browser.toggle_folder_focus();

        assert_eq!(
            folder_tree_labels(&view.folder_rows(&browser)),
            ["main", "└─ ◇ feature", "   └─ src",]
        );
        let key = crate::git_sessions::tests::add_session(
            &mut browser,
            "Linked conversation",
            linked.to_str().unwrap(),
            linked.to_str().unwrap(),
            main.join(".git").to_str().unwrap(),
            crate::domain::RuntimeStatus::Running,
            1,
        );
        view.terminals
            .borrow_mut()
            .launch(
                &crate::domain::LaunchCommand {
                    executable: "/bin/sh".into(),
                    args: vec!["-c".into(), "exec sleep 30".into()],
                    cwd: linked.clone(),
                    env: vec![],
                },
                Some(key),
                "Old terminal title".into(),
            )
            .unwrap();
        let rows = view.folder_rows(&browser);
        assert!(rows.iter().any(|row| matches!(row,
            FolderPaneRow::Conversation { title, status: crate::domain::RuntimeStatus::Running, .. }
            if title == "Linked conversation")));
        assert_eq!(
            rows.iter()
                .filter(|row| matches!(row, FolderPaneRow::Conversation { .. }))
                .count(),
            1
        );
        browser.expanded.remove(&main);
        assert_eq!(folder_tree_labels(&view.folder_rows(&browser)), ["main"]);
    }

    #[tokio::test]
    async fn folders_git_and_picker_share_open_session_identity_and_status() {
        use crate::{browser::HostedSession, domain::RuntimeStatus, git_sessions};

        let (mut browser, history) = git_sessions::tests::fixture().await;
        let waiting = RuntimeStatus::Waiting {
            approval: false,
            input: true,
        };
        let key = git_sessions::tests::add_session(
            &mut browser,
            "pending",
            "/repo",
            "/repo",
            "/repo/.git",
            waiting,
            5,
        );
        let other = git_sessions::tests::add_session(
            &mut browser,
            "another",
            "/repo",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Idle,
            10,
        );
        browser.apply(crate::browser::Update::Live {
            folders: Default::default(),
            poll_started: std::time::Instant::now(),
            generation: browser.generation,
            source: 0,
            statuses: [(key.clone(), waiting), (other.clone(), RuntimeStatus::Idle)].into(),
            titles: [
                (key.clone(), "Shared title".into()),
                (other.clone(), "Shared title".into()),
            ]
            .into(),
            sessions: Default::default(),
            unsaved: Default::default(),
            error: None,
        });
        browser.set_hosted_sessions(
            [(
                key.clone(),
                HostedSession {
                    folder: "/repo".into(),
                    title: "Old launcher title".into(),
                    status: Some(RuntimeStatus::Running),
                },
            )]
            .into(),
        );
        browser.open_folder("/repo".into());
        browser.toggle_folder_focus();
        let mut view = folder_view();
        let folder = folder_tree_labels(&view.folder_rows(&browser));
        assert_eq!(
            folder,
            [
                "repo",
                "├─ Input · Shared title",
                "├─ Idle · Shared title",
                "└─ ◇ feature"
            ]
        );
        let annotations = git_sessions::annotations(&browser, &history);
        assert_eq!(
            annotations
                .iter()
                .map(|row| (&row.session.key, row.status))
                .collect::<Vec<_>>(),
            [(&key, waiting), (&other, RuntimeStatus::Idle)]
        );

        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Char('~'), KeyModifiers::ALT),
        );
        view.stop_rows.update((
            browser.saved_session(&other).unwrap(),
            StopStatus::Progress("Stopping command cargo test…".into()),
        ));
        let picker = view.open_sessions.as_ref().unwrap();
        assert_eq!(picker.selected.as_ref(), Some(&other));
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|frame| picker.draw(frame, &browser, &view, &mut mouse::HitMap::default()))
            .unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert_eq!(rendered.matches("Input · Shared title").count(), 1);
        assert_eq!(
            rendered
                .matches("Stopping command cargo test… · Shared title")
                .count(),
            1
        );
        assert_eq!(rendered.matches("repo").count(), 1);
        assert!(rendered.contains("? → Actions"));
        assert!(!rendered.contains("→ Stop"));
        assert!(!rendered.contains("→ Info"));
        handle_key(&mut browser, &mut view, KeyCode::Char('?').into());
        assert!(view.help);
        let entries = filtered_menu_entries(&browser, &view);
        assert!(
            entries
                .iter()
                .any(|e| e.label == "Stop session" && e.shortcut == STOP_SESSION_SHORTCUT)
        );
        assert!(
            entries
                .iter()
                .any(|e| e.label == "Session information" && e.shortcut == "i")
        );
        handle_key(&mut browser, &mut view, KeyCode::Esc.into());
        assert!(!view.help);
        assert_eq!(
            view.open_sessions.as_ref().unwrap().selected.as_ref(),
            Some(&other)
        );
        view.open_sessions.as_mut().unwrap().selected = Some(key.clone());
        handle_key(&mut browser, &mut view, KeyCode::Char('?').into());

        browser.set_hosted_sessions(BTreeMap::new());
        browser.sources[0]
            .live
            .insert(key.clone(), RuntimeStatus::Unloaded);
        assert_eq!(browser.open_sessions()[0].0.key, other);
        assert!(
            unavailable(Command::ActivityKey(KeyCode::Enter.into()), &browser, &view).is_some()
        );
        assert!(unavailable(Command::ActivityKey(KeyCode::Esc.into()), &browser, &view).is_none());
        assert!(browser.all().iter().any(|session| session.key == key));
    }

    #[tokio::test]
    async fn session_shortcuts_use_the_highlighted_session_in_each_view() {
        use crate::domain::RuntimeStatus;
        use crate::git_sessions::tests::{add_session, fixture};

        let (mut browser, history) = fixture().await;
        browser.specs[0] = crate::browser::SourceSpec::Codex {
            binary: "codex".into(),
            source: crate::config::SourceConfig {
                id: crate::domain::SourceId("test".into()),
                home: "/codex".into(),
            },
        };
        browser.state_path = Some("/state/browser-state.json".into());
        let selected = add_session(
            &mut browser,
            "Selected session",
            "/repo",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Idle,
            2,
        );
        let other = add_session(
            &mut browser,
            "Other session",
            "/repo",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Idle,
            1,
        );
        browser.open_folder("/repo".into());
        browser.toggle_folder_focus();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let delete = key(KeyCode::Delete);
        let shift_delete = KeyEvent::new(KeyCode::Delete, KeyModifiers::SHIFT);
        let stop = [
            delete,
            key(KeyCode::Char('x')),
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::SHIFT),
        ];
        let mut chooser = folder_view();
        assert!(chooser.chooser_open());
        assert_eq!(
            handle_key(&mut browser, &mut chooser, delete),
            Action::Continue
        );
        assert!(chooser.single_stop.is_none());
        assert!(chooser.open_sessions.is_some());
        assert_eq!(
            handle_key(&mut browser, &mut chooser, delete),
            Action::OpenSessionRelease
        );

        let mut projects = View {
            focus: 0,
            ..Default::default()
        };
        let rows = projects.folder_rows(&browser);
        let row = rows
            .iter()
            .find(|row| matches!(row, FolderPaneRow::Conversation { key, .. } if key == &selected))
            .unwrap();
        projects.select_folder_row(&mut browser, row);
        assert_eq!(
            handle_key(&mut browser, &mut projects, delete),
            Action::OpenSessionRelease
        );
        assert_eq!(
            release_targets(&browser, &projects).unwrap()[0].session.key,
            selected
        );
        projects.stop_rows.update((
            browser.saved_session(&selected).unwrap(),
            StopStatus::Failed("Unverified · Provider unavailable".into()),
        ));
        press(&mut browser, &mut projects, KeyCode::Char('i'));
        assert_eq!(projects.info.as_ref().unwrap().session.key, selected);
        press(&mut browser, &mut projects, KeyCode::Char('d'));
        assert!(projects.stop_rows.is_empty());
        let mut git = View {
            history,
            git_focus: true,
            drawer_git: true,
            ..folder_view()
        };
        press(&mut browser, &mut git, KeyCode::Down);
        let mut sessions = View {
            focus: 1,
            ..View::default()
        };
        for (view, is_history) in [(&mut git, false), (&mut sessions, true)] {
            browser.selected = Some(if is_history {
                selected.clone()
            } else {
                other.clone()
            });
            for shortcut in &stop {
                assert_eq!(
                    handle_key(&mut browser, view, *shortcut),
                    Action::OpenSessionRelease
                );
                assert_eq!(
                    release_targets(&browser, view).unwrap()[0].session.key,
                    selected
                );
            }
            assert_eq!(
                handle_key(&mut browser, view, key(KeyCode::Char('i'))),
                Action::Continue
            );
            assert_eq!(view.info.as_ref().unwrap().session.key, selected);
            assert_eq!(
                handle_key(&mut browser, view, key(KeyCode::Esc)),
                Action::CloseInformation
            );
            assert_eq!(
                handle_key(&mut browser, view, shift_delete),
                if is_history {
                    Action::OpenSessionDelete
                } else {
                    Action::Continue
                }
            );
            let entries = menu_entries(&browser, view);
            assert!(
                entries
                    .iter()
                    .any(|e| e.command == Command::Info && e.shortcut == "i")
            );
            assert!(entries.iter().any(
                |e| e.command == Command::ReleaseSession && e.shortcut == STOP_SESSION_SHORTCUT
            ));
            assert_eq!(
                entries
                    .iter()
                    .any(|e| e.command == Command::DeleteSession && e.shortcut == "Shift+Del"),
                is_history
            );
        }

        browser.selected = Some(other.clone());
        handle_key(
            &mut browser,
            &mut sessions,
            KeyEvent::new(KeyCode::Char('~'), KeyModifiers::ALT),
        );
        browser.sources[0]
            .live
            .insert(other.clone(), RuntimeStatus::Unloaded);
        press(&mut browser, &mut sessions, KeyCode::Char('i'));
        assert_eq!(sessions.info.as_ref().unwrap().session.key, selected);
        assert!(matches!(
            sessions.workflow_modal(),
            Some(Modal::SessionInfo(_))
        ));
        browser.sources[0]
            .live
            .insert(other.clone(), RuntimeStatus::Running);
        assert_eq!(
            handle_key(&mut browser, &mut sessions, key(KeyCode::Esc)),
            Action::CloseInformation
        );
        assert_eq!(
            sessions.open_sessions.as_ref().unwrap().selected.as_ref(),
            Some(&selected)
        );
        assert_eq!(browser.selected.as_ref(), Some(&other));
        assert_eq!(
            handle_key(&mut browser, &mut sessions, shift_delete),
            Action::Continue
        );
        assert!(sessions.session_release.is_none());
        for shortcut in stop {
            assert_eq!(
                handle_key(&mut browser, &mut sessions, shortcut),
                Action::OpenSessionRelease
            );
            assert_eq!(
                release_targets(&browser, &sessions).unwrap()[0].session.key,
                selected
            );
            assert_eq!(
                sessions.open_sessions.as_ref().unwrap().selected.as_ref(),
                Some(&selected)
            );
        }
    }

    #[tokio::test]
    async fn worktree_views_share_unsaved_conversations_until_they_unload() {
        use crate::{browser::Update, domain::RuntimeStatus, git_sessions};

        let (mut browser, history) = git_sessions::tests::fixture().await;
        browser.open_folder("/worktree".into());
        browser.expanded.insert("/repo".into());
        let key = git_sessions::tests::add_session(
            &mut browser,
            "Separate saved session",
            "/worktree/src",
            "/worktree",
            "/repo/.git",
            RuntimeStatus::Unloaded,
            1,
        );
        let mut conversation = browser.all().pop().unwrap();
        conversation.key.native_id = "unsaved".into();
        conversation.title = crate::providers::codex_live::UNSAVED_TITLE.into();
        let mut view = folder_view();
        let generation = browser.generation;
        let snapshot = |status: RuntimeStatus, saved: bool| {
            let entry = (conversation.key.clone(), conversation.clone());
            Update::Live {
                poll_started: std::time::Instant::now(),
                folders: Default::default(),
                generation,
                source: 0,
                statuses: if status == RuntimeStatus::Unloaded {
                    [(key.clone(), RuntimeStatus::Unloaded)].into()
                } else {
                    [
                        (conversation.key.clone(), status),
                        (key.clone(), RuntimeStatus::Unloaded),
                    ]
                    .into()
                },
                sessions: if saved {
                    [entry.clone()].into()
                } else {
                    Default::default()
                },
                unsaved: if !saved && status != RuntimeStatus::Unloaded {
                    [entry].into()
                } else {
                    Default::default()
                },
                titles: Default::default(),
                error: None,
            }
        };
        for (status, saved) in [
            (RuntimeStatus::Idle, false),
            (
                RuntimeStatus::Waiting {
                    approval: true,
                    input: false,
                },
                false,
            ),
            (RuntimeStatus::Running, true),
            (RuntimeStatus::Unloaded, false),
        ] {
            browser.apply(snapshot(status, saved));
            let rows = view.folder_rows(&browser);
            let linked = rows
                .iter()
                .position(|row| {
                    matches!(row, FolderPaneRow::Folder(row)
                    if row.filter == FolderFilter::Path("/worktree".into()))
                })
                .unwrap();
            let annotations = git_sessions::annotations(&browser, &history);
            if status == RuntimeStatus::Unloaded {
                assert!(annotations.is_empty());
                assert!(
                    !rows
                        .iter()
                        .any(|row| matches!(row, FolderPaneRow::Conversation { .. }))
                );
            } else {
                assert_eq!(annotations.len(), 1);
                assert_eq!(annotations[0].root, Path::new("/worktree"));
                assert_eq!(annotations[0].session.key, conversation.key);
                assert_eq!(annotations[0].status, status);
                assert!(matches!(&rows[linked + 1], FolderPaneRow::Conversation {
                    title, status: row_status, depth, ..
                } if title == &annotations[0].session.title
                    && *row_status == status && *depth == rows[linked].depth() + 1));
                view.select_folder_row(&mut browser, &rows[linked]);
                assert_eq!(view.folder_selection(&browser, &rows), Some(linked));
                assert!(view.folder_child(&browser).is_none());
            }
            assert_eq!(
                browser.all().iter().any(|s| s.key == conversation.key),
                saved
            );
        }
    }

    #[tokio::test]
    async fn folder_shortcuts_land_on_visible_headings_with_open_sessions() {
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, _) = fixture().await;
        browser.open_folder("/repo".into());
        browser.toggle_folder_focus();
        for (id, cwd, root) in [
            ("parent", "/repo/src", "/repo"),
            ("linked", "/worktree/src", "/worktree"),
        ] {
            add_session(
                &mut browser,
                id,
                cwd,
                root,
                "/repo/.git",
                RuntimeStatus::Idle,
                1,
            );
        }
        let mut view = folder_view();
        let parent = FolderFilter::Path("/repo".into());
        let linked = FolderFilter::Path("/worktree".into());
        browser.select_folder(parent.clone());
        assert!(view.folder_child(&browser).is_none());
        let jump = |browser: &mut Browser, view: &mut View, code| {
            handle_key(browser, view, KeyEvent::new(code, KeyModifiers::CONTROL));
        };
        jump(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(browser.folder, parent);
        assert!(view.folder_child(&browser).is_none());
        jump(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(browser.folder, parent);
        browser.select_folder(linked);
        view.bindings = bindings::Bindings::from_config(
            "config.toml".into(),
            r#"[keybindings]
"folders.previous-session-folder" = ["F11"]"#,
        )
        .unwrap();
        assert!(
            menu_entries(&browser, &view)
                .iter()
                .any(|e| e.command == Command::PreviousSessionFolder && e.shortcut == "F11")
        );
        press(&mut browser, &mut view, KeyCode::F(11));
        assert_eq!(browser.folder, parent);
        assert!(view.folder_child(&browser).is_none());
        browser.expanded.remove(Path::new("/repo"));
        jump(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(browser.folder, parent);
        browser.expanded.insert("/repo".into());
        browser.sources[0]
            .live
            .retain(|key, _| key.native_id != "linked");
        browser.invalidate_views();
        jump(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(browser.folder, parent);
    }

    #[tokio::test]
    async fn folder_navigation_skips_sessions_and_linked_worktrees_in_both_directions() {
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, _) = fixture().await;
        browser.open_folder("/repo".into());
        browser.toggle_folder_focus();
        for name in ["a", "b", "c"] {
            add_session(
                &mut browser,
                name,
                "/repo/src",
                "/repo",
                "/repo/.git",
                RuntimeStatus::Idle,
                1,
            );
        }
        let mut view = folder_view();
        assert!(
            view.folder_rows(&browser)
                .iter()
                .any(|row| matches!(row, FolderPaneRow::Conversation { .. }))
        );
        assert!(view.folder_rows(&browser).iter().any(|row| matches!(row, FolderPaneRow::Folder(f) if f.checkout.as_ref().is_some_and(|checkout| checkout.linked))));
        browser.select_folder(FolderFilter::Path("/repo/src".into()));
        press(&mut browser, &mut view, KeyCode::Up);
        assert_eq!(browser.folder, FolderFilter::Path("/repo".into()));
        assert!(view.folder_child(&browser).is_none());
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(browser.folder, FolderFilter::Path("/repo/src".into()));
        assert!(view.folder_child(&browser).is_none());
    }

    #[tokio::test]
    async fn chooser_dims_rows_skipped_by_the_cursor() {
        let (mut browser, _) = crate::git_sessions::tests::fixture().await;
        browser.open_folder("/repo".into());
        crate::git_sessions::tests::add_session(
            &mut browser,
            "example session",
            "/repo/src",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Idle,
            1,
        );
        let view = folder_view();
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|frame| draw_pane(frame, frame.area(), 0, &browser, &view))
            .unwrap();
        let buffer = terminal.backend().buffer();
        for (label, dim) in [
            ("Unlinked folders", true),
            ("feature", true),
            ("example session", true),
            ("repo", false),
            ("src", false),
        ] {
            let cell = buffer
                .content
                .chunks(80)
                .find_map(|row| {
                    row.windows(label.len())
                        .find(|cells| cells.iter().map(|c| c.symbol()).collect::<String>() == label)
                        .map(|cells| &cells[0])
                })
                .unwrap_or_else(|| panic!("missing chooser label {label}"));
            assert_eq!(cell.modifier.contains(Modifier::DIM), dim, "{label}");
        }
    }

    #[tokio::test]
    async fn chooser_cursor_skips_recovery_groups_and_unavailable_paths() {
        use crate::domain::FolderStatus;
        let (mut browser, _) = crate::git_sessions::tests::fixture().await;
        browser.open_folder("/repo".into());
        browser.expanded.insert("/repo".into());
        browser
            .folders
            .insert("/worktree".into(), FolderStatus::Unlinked);
        let mut view = folder_view();
        let rows = view.folder_rows(&browser);
        assert!(rows.iter().any(
            |row| matches!(row, FolderPaneRow::Folder(f) if f.filter == FolderFilter::Unknown)
        ));
        assert!(rows.iter().any(|row| matches!(row, FolderPaneRow::Folder(f) if f.filter == FolderFilter::Path("/worktree".into()))));
        let expected: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                FolderPaneRow::Folder(FolderRow {
                    filter: FolderFilter::Path(path),
                    ..
                }) if path != Path::new("/worktree") => Some(FolderFilter::Path(path.clone())),
                _ => None,
            })
            .collect();
        assert!(!expected.is_empty());
        press(&mut browser, &mut view, KeyCode::Home);
        for folder in &expected {
            assert_eq!(&browser.folder, folder);
            press(&mut browser, &mut view, KeyCode::Down);
        }
        for folder in expected.iter().rev() {
            assert_eq!(&browser.folder, folder);
            press(&mut browser, &mut view, KeyCode::Up);
        }
        assert_eq!(browser.folder, expected[0]);
    }

    #[test]
    fn sessions_terminal_release_targets_the_highlighted_session() {
        use crate::{browser::Update, domain::RuntimeStatus};

        let temp = tempfile::tempdir().unwrap();
        let mut browser = entry_fixture(2, 1);
        let mut sessions = browser.all();
        for session in &mut sessions {
            session.cwd = Some(temp.path().into());
        }
        browser.state_path = Some(temp.path().join("state"));
        browser.begin_refresh();
        browser.apply(Update::Page {
            generation: 2,
            source: 0,
            sessions: sessions.clone(),
            warnings: vec![],
        });
        browser.apply(Update::Finished {
            generation: 2,
            source: 0,
            error: None,
        });
        browser.apply(Update::Live {
            poll_started: std::time::Instant::now(),
            unsaved: Default::default(),
            generation: 2,
            source: 0,
            statuses: sessions
                .iter()
                .map(|session| (session.key.clone(), RuntimeStatus::Idle))
                .collect(),
            folders: Default::default(),
            sessions: Default::default(),
            titles: Default::default(),
            error: None,
        });
        browser.open_folder(temp.path().into());
        browser.toggle_folder_focus();
        let mut view = selected_workspace_view(&browser, 1);
        for session in &sessions {
            view.terminals
                .borrow_mut()
                .launch(
                    &crate::domain::LaunchCommand {
                        executable: "/bin/sh".into(),
                        args: vec!["-c".into(), "exec sleep 30".into()],
                        cwd: temp.path().into(),
                        env: vec![],
                    },
                    Some(session.key.clone()),
                    session.title.clone(),
                )
                .unwrap();
        }
        view.sync_terminal_folders(&mut browser);
        press(&mut browser, &mut view, KeyCode::End);
        view.search_selected = Some(sessions[1].key.clone());
        browser.selected = Some(sessions[0].key.clone());
        assert_eq!(
            release_targets(&browser, &view).unwrap()[0].session.key,
            sessions[1].key,
        );

        open_help(&browser, &mut view);
        view.help_query = "stop session".into();
        let entries = filtered_menu_entries(&browser, &view);
        view.help_selected = entries
            .iter()
            .position(|entry| entry.label == "Stop session")
            .unwrap();
        assert_eq!(enter(&mut browser, &mut view), Action::OpenSessionRelease);
        assert_eq!(
            handle_key(&mut browser, &mut view, KeyEvent::from(KeyCode::Delete)),
            Action::OpenSessionRelease,
        );
        assert_eq!(folder_release_targets(&browser, &view).unwrap().len(), 2);
        assert!(
            menu_entries(&browser, &view)
                .iter()
                .any(|entry| entry.label == "Stop sessions…")
        );
        assert_eq!(view.terminals.borrow().open_terminals().count(), 2);
    }

    #[test]
    fn navigation_coalescing_is_only_for_main_lists() {
        let mut view = View::default();
        for (focus, git_focus) in [(0, false), (1, false), (1, true)] {
            view.focus = focus;
            view.git_focus = git_focus;
            assert!(view.coalesce_navigation());
            view.editing = true;
            assert!(!view.coalesce_navigation());
            view.editing = false;
            view.help = true;
            assert!(!view.coalesce_navigation());
            view.help = false;
        }
        view.git_focus = false;
        view.terminals.borrow_mut().active = Some(1);
        assert!(!view.coalesce_navigation());
        view.focus = 0;
        assert!(view.coalesce_navigation());
    }

    fn choose_action(browser: &mut Browser, view: &mut View, command: Command) -> Action {
        open_help(browser, view);
        view.help_selected = menu_entries(browser, view)
            .iter()
            .position(|entry| entry.command == command)
            .unwrap();
        enter(browser, view)
    }

    fn folder_view() -> View {
        let mut view = View::default();
        view.toggle_drawer();
        view
    }

    fn press(browser: &mut Browser, view: &mut View, code: KeyCode) {
        handle_key(browser, view, KeyEvent::new(code, KeyModifiers::NONE));
    }

    pub(super) fn entry_fixture(count: usize, sources: usize) -> Browser {
        use crate::browser::{SourceSpec, Update};
        let mut browser = Browser::new(
            (0..sources)
                .map(|i| SourceSpec::Codex {
                    binary: "codex".into(),
                    source: crate::config::SourceConfig {
                        id: crate::domain::SourceId(format!("source-{i}")),
                        home: "/tmp".into(),
                    },
                })
                .collect(),
        );
        browser.begin_refresh();
        for source in 0..sources {
            let sessions = if source == 0 {
                (0..count).map(|i| serde_json::from_value(serde_json::json!({
                    "key": {"provider":"codex","source_id":"source-0","native_id":format!("session-{i}")},
                    "title":format!("Session {i}"), "cwd":"/tmp",
                    "created_at":1,"updated_at":2,"archived":false,"source_kind":null,"git":null
                })).unwrap()).collect()
            } else {
                vec![]
            };
            browser.apply(Update::Page {
                generation: 1,
                source,
                sessions,
                warnings: vec![],
            });
            browser.apply(Update::Finished {
                generation: 1,
                source,
                error: None,
            });
        }
        browser.open_folder("/tmp".into());
        browser
    }

    #[test]
    fn displayed_folder_follows_workspace_visibility() {
        let mut browser = entry_fixture(1, 1);
        let mut view = View::default();
        browser.open_folder("/selected worktree/subdir".into());
        view.show_workspace_tab(0);
        assert_eq!(
            displayed_folder(&browser, &view, None),
            Some("/selected worktree/subdir".into())
        );
        browser.folder = FolderFilter::All;
        assert_eq!(displayed_folder(&browser, &view, None), None);
        let key = browser.visible()[0].key.clone();
        let command = crate::domain::LaunchCommand {
            executable: "/bin/sleep".into(),
            args: vec!["30".into()],
            cwd: std::env::current_dir().unwrap(),
            env: vec![],
        };
        view.terminals
            .get_mut()
            .launch(&command, Some(key), "fixture".into())
            .unwrap();
        let displayed = view.terminals.borrow().active;
        browser.open_folder("/another folder".into());
        assert_eq!(
            displayed_folder(&browser, &view, displayed),
            Some("/another folder".into())
        );
        view.drawer_open = false;
        assert_eq!(
            displayed_folder(&browser, &view, displayed),
            Some("/tmp".into())
        );
        assert_eq!(displayed_folder(&browser, &view, None), None);
    }

    #[test]
    fn workspace_search_and_creation_follow_selected_directory() {
        let mut browser = entry_fixture(1, 1);
        let mut view = View {
            drawer_open: true,
            focus: 1,
            editing: true,
            workspace_startup_folder: Some("/different-startup-folder".into()),
            search_control: 4,
            ..View::default()
        };
        view.show_workspace_tab(1);
        browser.open_folder("/tmp/another-checkout".into());
        assert!(search_rows(&browser, &view).is_empty());
        let toggle_scope = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL);
        view.search_control = 0;
        handle_area_key(&mut browser, &mut view, toggle_scope);
        view.search_control = 4;
        assert!(search_rows(&browser, &view).is_empty());
        browser.open_folder("/tmp".into());
        assert_eq!(search_rows(&browser, &view).len(), 1);

        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut display = Terminal::new(backend).unwrap();
        display
            .draw(|frame| {
                draw_workspace_sessions(
                    frame,
                    frame.area(),
                    &browser,
                    &view,
                    &mut mouse::HitMap::default(),
                )
            })
            .unwrap();
        let screen = display
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(screen.contains("[ New session ]"));
        assert!(screen.contains("Session 0"));

        view.search_control = 6;
        assert_eq!(
            handle_area_key(&mut browser, &mut view, KeyCode::Enter.into()),
            Action::Continue
        );
        assert_eq!(view.creation_folder.as_deref(), Some(Path::new("/tmp")));
        handle_area_key(&mut browser, &mut view, KeyCode::Esc.into());
        browser.open_folder("/tmp/another-checkout".into());
        assert!(search_rows(&browser, &view).is_empty());
    }

    fn enter(browser: &mut Browser, view: &mut View) -> Action {
        handle_key(
            browser,
            view,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
    }

    #[test]
    fn activity_animates_in_lists_search_and_session_information() {
        assert_browser_activity_animation(RuntimeStatus::Running);
        assert_browser_activity_animation(RuntimeStatus::Idle);
        assert_browser_activity_animation(RuntimeStatus::Waiting {
            approval: false,
            input: true,
        });
        assert_browser_activity_animation(RuntimeStatus::Waiting {
            approval: true,
            input: false,
        });
    }

    fn is_animated_activity(status: RuntimeStatus, cell: &ratatui::buffer::Cell) -> bool {
        match status {
            RuntimeStatus::Idle => matches!(cell.fg, Color::Rgb(255, 255, 171..=194)),
            RuntimeStatus::Waiting { .. } => cell.fg == Color::Rgb(255, 210, 128),
            _ => cell.fg == Color::Rgb(20, 200, 40),
        }
    }

    #[test]
    fn remote_review_updates_only_its_owner_and_invalidates_cached_views() {
        let mut browser = entry_fixture(2, 1);
        let owner = browser.visible()[0].key.clone();
        let other = browser.visible()[1].key.clone();
        let mut view = folder_view();
        let revision = browser.view_revision;
        view.terminals
            .get_mut()
            .remote_reviews
            .insert(owner.clone());
        assert!(view.sync_reviews(&mut browser));
        assert_ne!(browser.view_revision, revision);
        assert!(
            browser
                .display_status(&owner, RuntimeStatus::Idle)
                .reviewing
        );
        assert!(
            !browser
                .display_status(&other, RuntimeStatus::Idle)
                .reviewing
        );
        assert!(!view.sync_reviews(&mut browser));
        view.terminals.get_mut().remote_reviews.clear();
        assert!(view.sync_reviews(&mut browser));
        assert!(
            !browser
                .display_status(&owner, RuntimeStatus::Idle)
                .reviewing
        );
    }

    #[test]
    fn pending_question_interrupts_hosted_review_and_resumes_after_answer() {
        use crate::browser::{HostedSession, NativeWaiting, Update};
        let mut browser = entry_fixture(1, 1);
        let key = browser.visible()[0].key.clone();
        browser.reviewing.insert(key.clone());
        browser.set_hosted_sessions(
            [(
                key.clone(),
                HostedSession {
                    folder: "/tmp".into(),
                    title: "Agent".into(),
                    status: Some(RuntimeStatus::Running),
                },
            )]
            .into(),
        );
        for pending in [true, false] {
            let status = if pending {
                RuntimeStatus::Waiting {
                    approval: false,
                    input: true,
                }
            } else {
                RuntimeStatus::Running
            };
            browser.apply(Update::StandaloneLive {
                generation: browser.generation,
                source: 0,
                poll_started: std::time::Instant::now(),
                threads: [(key.clone(), (status, None))].into(),
                waiting: pending
                    .then(|| {
                        (
                            key.clone(),
                            NativeWaiting {
                                call_id: "ask".into(),
                                first_observed_ns: None,
                            },
                        )
                    })
                    .into_iter()
                    .collect(),
            });
            let display = browser.display_status(&key, browser.runtime_status(&key));
            assert_eq!(
                display.label(),
                Some(if pending {
                    "Waiting for input"
                } else {
                    "Reviewing"
                })
            );
            assert_eq!(display.reviewing, !pending);
        }
    }

    #[test]
    fn reviewing_yields_to_blockers_then_reveals_the_unseen_result() {
        use crate::activity_animation::{Indicator, REVIEWING};
        let mut browser = entry_fixture(1, 1);
        let key = browser.visible()[0].key.clone();
        browser.reviewing.insert(key.clone());
        browser.unseen_completions.insert(key.clone(), 1);
        let view = folder_view();
        for (runtime, rank) in [
            (
                RuntimeStatus::Waiting {
                    approval: true,
                    input: false,
                },
                0,
            ),
            (
                RuntimeStatus::Waiting {
                    approval: false,
                    input: true,
                },
                0,
            ),
            (RuntimeStatus::Error, 1),
            (RuntimeStatus::Running, 2),
            (RuntimeStatus::Idle, 2),
        ] {
            let display = browser.display_status(&key, runtime);
            assert_eq!(display.open_priority(), rank);
            assert_eq!(display.reviewing, rank == 2);
            if display.reviewing {
                assert!(matches!(Indicator::from(display), Indicator::Static("▶ ")));
                let span = git_session_status_span(&view, display);
                assert_eq!(span.content, "▶ Reviewing");
                assert_eq!(span.style.fg, Some(REVIEWING));
            }
        }
        browser.reviewing.clear();
        assert_eq!(
            browser
                .display_status(&key, RuntimeStatus::Idle)
                .open_priority(),
            3
        );
        assert_eq!(
            browser
                .display_status(&key, RuntimeStatus::Running)
                .open_priority(),
            4
        );
        browser.unseen_completions.clear();
        assert_eq!(
            browser
                .display_status(&key, RuntimeStatus::Idle)
                .open_priority(),
            5
        );
    }

    #[test]
    fn session_list_activity_keeps_its_pulse_phase_when_scrolled() {
        let mut browser = entry_fixture(10, 1);
        let sessions = browser.visible();
        browser.selected = Some(sessions[0].key.clone());
        browser.sources[0]
            .live
            .insert(sessions[2].key.clone(), RuntimeStatus::Idle);
        let view = folder_view();
        view.activity_animation
            .set_palette(Some(crate::activity_animation::Palette { green: None }));
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 16)).unwrap();
        let start = std::time::Instant::now();
        let mut render = |browser: &Browser, elapsed| {
            terminal
                .draw(|frame| {
                    draw_pane(frame, frame.area(), 1, browser, &view);
                    view.activity_animation
                        .finish(frame, start + Duration::from_millis(elapsed));
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            buffer
                .content
                .chunks_exact(usize::from(buffer.area.width))
                .enumerate()
                .find_map(|(y, row)| {
                    row.windows(4)
                        .find(|cells| cells.iter().map(|c| c.symbol()).eq(["I", "d", "l", "e"]))
                        .map(|cells| {
                            assert!(cells.iter().all(|c| c.fg == cells[0].fg));
                            (y, cells[0].fg)
                        })
                })
                .unwrap()
        };
        render(&browser, 0);
        // Third entry: six content rows at 35 ms each, plus the 300 ms rise.
        let (original_y, original_color) = render(&browser, 510);
        assert_eq!(original_color, Color::Rgb(255, 255, 194));
        browser.selected = Some(sessions[view.session_page_size.get() + 1].key.clone());
        let (scrolled_y, scrolled_color) = render(&browser, 510);
        assert!(scrolled_y < original_y);
        assert_eq!(scrolled_color, original_color);
    }

    fn assert_browser_activity_animation(status: RuntimeStatus) {
        let mut browser = entry_fixture(10, 1);
        let session = browser.visible()[0].clone();
        browser.selected = Some(session.key.clone());
        browser.sources[0].live.insert(session.key.clone(), status);
        browser.deep_search = true;
        let mut view = folder_view();
        let waiting = matches!(status, RuntimeStatus::Waiting { .. });
        if waiting {
            let mut detail = session.clone();
            detail.cwd = Some("/different-folder".into());
            browser
                .details
                .insert(session.key.clone(), Ok(Some(detail)));
        }
        view.activity_animation
            .set_palette(Some(crate::activity_animation::Palette {
                green: Some([20, 200, 40]),
            }));
        let now = std::time::Instant::now();
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 26)).unwrap();
        let mut render = |view: &View, browser: &Browser, surface, elapsed| {
            let mut deadline = None;
            terminal
                .draw(|frame| {
                    match surface {
                        0 | 1 => draw_pane(frame, frame.area(), surface, browser, view),
                        2 => draw_search(frame, browser, view, &mut mouse::HitMap::default()),
                        _ => draw(frame, browser, view),
                    }
                    deadline = view
                        .activity_animation
                        .finish(frame, now + Duration::from_millis(elapsed));
                })
                .unwrap();
            let cells = &terminal.backend().buffer().content;
            let animated = cells
                .iter()
                .filter(|c| is_animated_activity(status, c))
                .map(|c| c.symbol())
                .collect::<String>();
            if surface == 2 {
                assert!(
                    cells.iter().any(|c| c.fg == Color::Green),
                    "deep search stays green"
                );
            }
            if waiting && surface == 1 && browser.selected.as_ref() == Some(&session.key) {
                let steady = cells
                    .iter()
                    .filter(|c| c.fg == WAITING_COLOR)
                    .map(|c| c.symbol())
                    .collect::<String>();
                assert!(steady.contains("Folder changed"), "{steady}");
            }
            if status == RuntimeStatus::Running && surface != 0 {
                assert!(!animated.contains("Running"));
                let green = cells
                    .iter()
                    .filter(|c| c.fg == crate::activity_animation::RUNNING)
                    .map(|c| c.symbol())
                    .collect::<String>();
                if green.contains("⠋ Running") {
                    assert!(deadline.is_some());
                    return ("Running".into(), deadline);
                }
            }
            (animated, deadline)
        };
        let elapsed = match status {
            RuntimeStatus::Idle => 300,
            RuntimeStatus::Waiting { .. } => 200,
            _ => 0,
        };
        let label = status.label().unwrap();
        let label = if waiting {
            format!("?{}", label.replace(' ', ""))
        } else if status == RuntimeStatus::Idle {
            format!("○{label}")
        } else {
            label.to_owned()
        };
        render(&view, &browser, 0, 0);
        let (folders, deadline) = render(&view, &browser, 0, elapsed);
        assert!(folders.contains("tmp"), "{folders}");
        assert!(deadline.is_some());
        render(&view, &browser, 1, 0);
        assert_eq!(render(&view, &browser, 1, elapsed).0, label);
        assert_eq!(render(&view, &browser, 2, elapsed).0, label);
        browser.selected = Some(browser.visible().last().unwrap().key.clone());
        assert_eq!(render(&view, &browser, 1, elapsed), (String::new(), None));

        view.info = Some(InfoModal::new(&browser, session.clone()));
        render(&view, &browser, 3, elapsed);
        assert_eq!(render(&view, &browser, 3, elapsed * 2).0, label);
        browser.sources[0]
            .live
            .insert(session.key.clone(), RuntimeStatus::Idle);
        view.activity_animation.set_palette(None);
        view.info.as_mut().unwrap().refresh(&browser);
        assert_eq!(
            render(&view, &browser, 3, elapsed * 2),
            (String::new(), None)
        );
    }

    #[tokio::test]
    async fn git_activity_annotations_and_branches_animate() {
        assert_git_activity_animation(RuntimeStatus::Running).await;
        assert_git_activity_animation(RuntimeStatus::Idle).await;
        assert_git_activity_animation(RuntimeStatus::Waiting {
            approval: true,
            input: false,
        })
        .await;
    }

    async fn assert_git_activity_animation(status: RuntimeStatus) {
        use crate::git::{RefKind, RefLabel};
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, mut history) = fixture().await;
        select_git_fixture(&mut browser, "/repo/.git");
        add_session(
            &mut browser,
            "Agent",
            "/worktree",
            "/worktree",
            "/repo/.git",
            status,
            1,
        );
        history.set_references(std::collections::BTreeMap::from([(
            "head".into(),
            vec![
                RefLabel {
                    kind: RefKind::Local,
                    name: "feature".into(),
                },
                RefLabel {
                    kind: RefKind::Local,
                    name: "unattached".into(),
                },
            ],
        )]));
        let view = View {
            history,
            git_focus: true,
            drawer_git: true,
            ..folder_view()
        };
        view.activity_animation
            .set_palette(Some(crate::activity_animation::Palette {
                green: Some([20, 200, 40]),
            }));
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 26)).unwrap();
        let now = std::time::Instant::now();
        let elapsed = match status {
            RuntimeStatus::Idle => 300,
            RuntimeStatus::Waiting { .. } => 200,
            _ => 0,
        };
        for ms in [0, elapsed] {
            terminal
                .draw(|frame| {
                    draw(frame, &browser, &view);
                    assert!(
                        view.activity_animation
                            .finish(frame, now + Duration::from_millis(ms))
                            .is_some()
                    );
                })
                .unwrap();
        }
        let cells = &terminal.backend().buffer().content;
        let animated = cells
            .iter()
            .filter(|c| is_animated_activity(status, c))
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(animated.contains("[feature]"), "{animated}");
        if status == RuntimeStatus::Running {
            let steady = cells
                .iter()
                .filter(|c| c.fg == crate::activity_animation::RUNNING)
                .map(|c| c.symbol())
                .collect::<String>();
            assert!(steady.contains("⠋ Running"), "{steady}");
        } else {
            assert!(animated.contains(status.compact_label()), "{animated}");
        }
        assert!(!animated.contains("unattached"), "{animated}");
        let steady = cells
            .iter()
            .filter(|c| c.fg == Color::Yellow)
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(steady.contains("[unattached]"), "{steady}");
    }

    #[tokio::test]
    async fn git_reference_open_icon_pulses_with_the_current_palette() {
        use crate::git::{BranchStatus, RefKind, RefLabel};
        let (mut browser, mut history) = crate::git_sessions::tests::fixture().await;
        select_git_fixture(&mut browser, "/repo/.git");
        let repo = browser
            .repositories
            .get_mut(Path::new("/repo/.git"))
            .unwrap();
        repo.worktrees[1].branch_status = Some(BranchStatus::Open);
        history.set_worktrees(browser.repositories.get(Path::new("/repo/.git")), &browser);
        history.set_references(std::collections::BTreeMap::from([(
            "head".into(),
            vec![RefLabel {
                kind: RefKind::Local,
                name: "feature".into(),
            }],
        )]));
        let mut view = View {
            history,
            git_focus: true,
            drawer_git: true,
            ..folder_view()
        };
        view.activity_animation
            .set_palette(Some(crate::activity_animation::Palette { green: None }));
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 26)).unwrap();
        let now = std::time::Instant::now();
        for (background, base) in [
            (None, crate::activity_animation::LAVENDER),
            (Some([240; 3]), crate::activity_animation::VIOLET),
        ] {
            view.terminal_background = background;
            for ms in [0, 520] {
                terminal
                    .draw(|frame| {
                        draw(frame, &browser, &view);
                        assert!(
                            view.activity_animation
                                .finish(frame, now + Duration::from_millis(ms))
                                .is_some()
                        );
                    })
                    .unwrap();
                let cells = &terminal.backend().buffer().content;
                let index = cells.iter().position(|cell| cell.symbol() == "⑂").unwrap();
                assert_eq!(cells[index].fg == base, ms == 0);
                assert_eq!(cells[index + 2].symbol(), "f");
                assert_eq!(cells[index + 2].fg, crate::git_render::BRANCH_COLOR);
            }
        }
    }

    #[test]
    fn sessions_create_row_uses_existing_launch_and_preserves_session_navigation() {
        for sources in 1..=2 {
            let mut browser = entry_fixture(20, sources);
            let mut view = View::default();
            let first = browser.visible()[0].clone();
            let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 12)).unwrap();
            let rendered_rows = |terminal: &mut Terminal<ratatui::backend::TestBackend>,
                                 browser: &Browser,
                                 view: &View| {
                terminal
                    .draw(|frame| draw_pane(frame, frame.area(), 1, browser, view))
                    .unwrap();
                let buffer = terminal.backend().buffer();
                buffer
                    .content
                    .chunks(usize::from(buffer.area.width))
                    .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                    .collect::<Vec<_>>()
            };
            let rows = rendered_rows(&mut terminal, &browser, &view);
            assert!(!rows.join("\n").contains(CREATE_SESSION_LIST_LABEL));
            assert_eq!(rows[2].chars().skip(1).take(2).collect::<String>(), "> ");
            assert!(rows[2].contains(&format!(">   {}", first.title)));

            press(&mut browser, &mut view, KeyCode::End);
            assert!(view.session_create_selected(&browser));
            assert_eq!(
                execute_command(Command::DeleteSession, &mut browser, &mut view),
                Action::Continue
            );
            press(&mut browser, &mut view, KeyCode::Up);
            let last = browser.visible().pop().unwrap();
            assert_eq!(browser.selected.as_ref(), Some(&last.key));
            assert_eq!(enter(&mut browser, &mut view), Action::ResumeSelected);

            press(&mut browser, &mut view, KeyCode::Down);
            assert!(view.session_create_selected(&browser));
            for (width, label, start) in [
                (80, CREATE_SESSION_LIST_LABEL, 27),
                (24, "[ New session · n ]", 3),
                (16, "[ n New ]", 4),
            ] {
                terminal.backend_mut().resize(width, 12);
                terminal.resize(Rect::new(0, 0, width, 12)).unwrap();
                let rows = rendered_rows(&mut terminal, &browser, &view);
                assert!(rows[9].contains(label), "{}", rows[9]);
                assert_eq!(rows[9].chars().position(|c| c == '['), Some(start));
                assert_eq!(rows[9].chars().nth(1), Some(' '));
                assert_eq!(rows[8].chars().nth(1), Some(' '));
                assert_eq!(rows[10].chars().nth(1), Some(' '));
            }
            let expected = if sources == 1 {
                Action::CreateNew(0)
            } else {
                Action::Continue
            };
            assert_eq!(enter(&mut browser, &mut view), expected);
            assert_eq!(view.source_picker, (sources > 1).then_some(0));
            assert_eq!(view.creation_folder.as_deref(), Some(Path::new("/tmp")));
            assert!(!view.automatic_creation);

            terminal.backend_mut().resize(80, 12);
            terminal.resize(Rect::new(0, 0, 80, 12)).unwrap();
            browser.begin_refresh();
            assert!(
                !rendered_rows(&mut terminal, &browser, &View::default())
                    .join("\n")
                    .contains(CREATE_SESSION_LIST_LABEL)
            );
        }
    }

    #[test]
    fn sessions_selection_tints_the_full_row_and_follows_focus() {
        let mut browser = entry_fixture(2, 1);
        let mut view = View::default();
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 12)).unwrap();
        let session = browser.visible().pop().unwrap();
        browser.sources[0]
            .live
            .insert(session.key, RuntimeStatus::Idle);
        let render = |terminal: &mut Terminal<_>, browser: &Browser, view: &View| {
            terminal
                .draw(|frame| draw_pane(frame, frame.area(), 1, browser, view))
                .unwrap();
        };
        for (terminal_background, tint) in [
            (Some([0; 3]), Color::Rgb(23, 23, 23)),
            (Some([255; 3]), Color::Rgb(232, 232, 232)),
            (None, Color::Reset),
        ] {
            view.terminal_background = terminal_background;
            press(&mut browser, &mut view, KeyCode::End);
            render(&mut terminal, &browser, &view);
            let buffer = terminal.backend().buffer();
            let label = &buffer[(27, 9)];
            assert_eq!(label.symbol(), "[");
            assert_eq!(label.fg, Color::Reset);
            assert!(!label.modifier.contains(Modifier::BOLD));
            assert_eq!(buffer[(1, 9)].symbol(), " ");
            assert!((8..=10).all(|y| (1..78).all(|x| buffer[(x, y)].bg == tint)));
            assert_eq!(
                label.modifier.contains(Modifier::REVERSED),
                terminal_background.is_none()
            );
            assert_eq!(buffer[(27, 5)].bg, Color::Reset);

            press(&mut browser, &mut view, KeyCode::Up);
            render(&mut terminal, &browser, &view);
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(27, 9)].bg, Color::Reset);
            assert!((1..78).all(|x| buffer[(x, 5)].bg == tint));
            assert!((3..78).any(|x| buffer[(x, 5)].fg == IDLE_COLOR));

            view.toggle_drawer();
            render(&mut terminal, &browser, &view);
            let marker = &terminal.backend().buffer()[(1, 5)];
            assert_eq!(marker.symbol(), ">");
            assert_eq!(marker.bg, Color::Reset);
            assert!(marker.modifier.contains(Modifier::DIM));
            view = View::default();
        }
    }

    #[test]
    fn sessions_new_session_action_ignores_session_count() {
        for count in 0..=2 {
            let mut browser = entry_fixture(count, 1);
            let mut view = selected_workspace_view(&browser, 1);
            let entry = menu_entries(&browser, &view)
                .into_iter()
                .find(|entry| entry.command == Command::Create)
                .unwrap();
            assert!(entry.shortcut.is_empty());
            assert_eq!(entry.label, "Create new session");
            assert_eq!(
                choose_action(&mut browser, &mut view, Command::Create),
                Action::Continue
            );
            assert_eq!(view.context(), 1);
            assert!(view.drawer_open);
            assert!(view.dialog_area);
            assert_eq!(view.source_control, 2);
            assert!(view.new_session_dialog);
            assert_eq!(enter(&mut browser, &mut view), Action::CreateNew(0));
            assert_eq!(view.context(), 1);
        }
    }

    #[test]
    fn sessions_new_session_selects_source_and_cancels() {
        let mut browser = entry_fixture(2, 2);
        let mut view = selected_workspace_view(&browser, 1);
        choose_action(&mut browser, &mut view, Command::Create);
        assert_eq!(view.source_picker, Some(0));
        assert!(view.drawer_open);
        assert!(view.dialog_area);
        assert_eq!(view.creation_folder, Some("/tmp".into()));
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(enter(&mut browser, &mut view), Action::CreateNew(1));

        choose_action(&mut browser, &mut view, Command::Create);
        assert_eq!(
            handle_key(
                &mut browser,
                &mut view,
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
            ),
            Action::Continue
        );
        assert!(view.source_picker.is_none());
        assert!(view.drawer_open);
        assert_eq!(view.context(), 1);
    }

    #[test]
    fn new_session_folder_picker_browses_without_changing_workspace() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("undiscovered");
        std::fs::create_dir(&child).unwrap();
        let mut browser = entry_fixture(1, 1);
        browser.open_folder(root.path().to_owned());
        let mut view = selected_workspace_view(&browser, 1);
        choose_action(&mut browser, &mut view, Command::Create);
        assert_eq!(view.creation_folder.as_deref(), Some(root.path()));
        press(&mut browser, &mut view, KeyCode::Tab);
        enter(&mut browser, &mut view);
        let destination = view.creation_destination.as_mut().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while destination.picker.loading {
            destination.picker.tick(&mut destination.input);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            destination
                .picker
                .click_path(&mut destination.input, &child, false)
        );
        while destination.picker.loading {
            destination.picker.tick(&mut destination.input);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        press(&mut browser, &mut view, KeyCode::Tab);
        press(&mut browser, &mut view, KeyCode::Tab);
        enter(&mut browser, &mut view);
        assert!(view.creation_destination.is_none());
        assert_eq!(view.creation_folder.as_ref(), Some(&child));
        assert_eq!(enter(&mut browser, &mut view), Action::CreateNew(0));
        press(&mut browser, &mut view, KeyCode::Esc);
        assert_eq!(browser.folder, FolderFilter::Path(root.path().into()));
        choose_action(&mut browser, &mut view, Command::Create);
        assert_eq!(view.creation_folder.as_deref(), Some(root.path()));
    }

    #[test]
    fn folder_new_session_respects_unavailable_states() {
        for mode in 0..3 {
            let mut browser = entry_fixture(1, 1);
            match mode {
                0 => browser.sources[0].loading = true,
                1 => browser.specs.clear(),
                _ => browser.folder = FolderFilter::Unknown,
            }
            let mut view = folder_view();
            assert!(unavailable(Command::Create, &browser, &view).is_some());
            assert!(
                menu_entries(&browser, &view)
                    .iter()
                    .all(|entry| entry.command != Command::Create)
            );
            assert_eq!(
                execute_command(Command::Create, &mut browser, &mut view),
                Action::Continue
            );
            assert!(view.message.is_some());
            assert!(view.drawer_open);
            assert_eq!(view.focus, 0);
            assert!(view.source_picker.is_none());
        }
    }

    #[test]
    fn git_worktree_location_entry_preserves_scope_until_a_session_opens() {
        for count in 0..=2 {
            let mut browser = entry_fixture(count, 1);
            browser.query = "does not match".into();
            let mut view = folder_view();
            let action = enter_folder(&mut browser, &mut view);
            assert_eq!(
                action,
                match count {
                    0 => Action::CreateNew(0),
                    1 => Action::ResumeSelected,
                    _ => Action::Continue,
                }
            );
            if count == 2 {
                assert_eq!(view.focus, 1);
                assert!(view.drawer_open && view.context() == 1);
                assert!(browser.query.is_empty());
            } else {
                assert_eq!(view.focus, 0);
                assert!(view.drawer_open);
                assert_eq!(browser.query, "does not match");
            }
            if count == 1 {
                assert_eq!(view.resume_selection, Some(browser.all()[0].key.clone()));
            }
        }
    }

    #[test]
    fn git_worktree_location_entry_waits_for_complete_inventory() {
        for count in 0..=1 {
            for mode in 0..3 {
                let mut browser = entry_fixture(count, 1);
                match mode {
                    0 => browser.sources[0].loading = true,
                    1 => browser.sources[0].error = Some("offline".into()),
                    _ => browser.sources[0].warnings.push("incomplete".into()),
                }
                let mut view = folder_view();
                assert_eq!(enter_folder(&mut browser, &mut view), Action::Continue);
                assert_eq!(view.focus, 1);
                assert!(view.drawer_open && view.context() == 1);
                assert!(view.source_picker.is_none());
            }
        }
    }

    #[test]
    fn empty_sessions_pane_looks_past_filters_without_clearing_them() {
        let mut browser = entry_fixture(1, 1);
        browser.query = "does not match".into();
        let mut view = View::default();
        assert!(browser.visible().is_empty());
        assert_eq!(enter(&mut browser, &mut view), Action::ResumeSelected);
        assert!(browser.visible().is_empty());
        assert_eq!(view.resume_selection, Some(browser.all()[0].key.clone()));
        assert!(view.creation_folder.is_none());
    }

    #[test]
    fn git_worktree_location_entry_focuses_sessions_for_open_terminals_without_history() {
        let temp = tempfile::tempdir().unwrap();
        let mut browser = entry_fixture(0, 1);
        browser.open_folder(temp.path().to_owned());
        let mut view = folder_view();
        let first = launch_folder_terminal(&view, temp.path(), "First terminal");
        let second = launch_folder_terminal(&view, temp.path(), "Second terminal");
        assert_eq!(enter_folder(&mut browser, &mut view), Action::Continue);
        assert!(view.drawer_open && view.context() == 1);
        assert_eq!(view.focus, 1);
        assert!(view.terminals.borrow().active.is_some());
        assert!(view.creation_folder.is_none());
        assert_eq!(view.selected_session_terminal(&browser), Some(first));

        let mut display = Terminal::new(ratatui::backend::TestBackend::new(100, 12)).unwrap();
        display
            .draw(|frame| draw_pane(frame, frame.area(), 1, &browser, &view))
            .unwrap();
        let text: String = display
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("First terminal"));
        assert!(text.contains("Second terminal"));

        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(view.selected_session_terminal(&browser), Some(first));
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(view.selected_session_terminal(&browser), Some(second));
        assert_eq!(enter(&mut browser, &mut view), Action::Continue);
        assert_eq!(view.terminals.borrow().active, Some(second));
        assert_eq!(view.terminals.borrow().open_terminals().count(), 2);
    }

    #[test]
    fn reusing_a_session_promotes_its_preview_and_waits_for_closing() {
        let temp = tempfile::tempdir().unwrap();
        let mut browser = entry_fixture(1, 1);
        let key = browser.visible()[0].key.clone();
        let mut view = View::default();
        view.session_preview.borrow_mut().key = Some(key.clone());
        view.session_preview
            .borrow_mut()
            .terminals
            .launch_preview(
                &crate::domain::LaunchCommand {
                    executable: "/bin/sh".into(),
                    args: vec!["-c".into(), "exec sleep 30".into()],
                    cwd: temp.path().into(),
                    env: vec![],
                },
                key.clone(),
                "Existing preview".into(),
            )
            .unwrap();
        assert!(session_navigation::reuse(&mut browser, &mut view, &key).is_some());
        assert!(view.session_preview.borrow().terminals.is_empty());
        let id = view.terminals.borrow().active.unwrap();
        assert!(session_navigation::reuse(&mut browser, &mut view, &key).is_some());
        assert_eq!(view.terminals.borrow().active, Some(id));
        let mut manager = view.terminals.borrow_mut();
        let reviewed = manager.session_terminals(&key);
        manager.close_session_terminals(&key, &reviewed).unwrap();
        drop(manager);
        assert!(session_navigation::reuse(&mut browser, &mut view, &key).is_some());
        assert!(
            view.message
                .as_deref()
                .is_some_and(|text| text.contains("stopping"))
        );
        assert_eq!(view.terminals.borrow().open_terminals().count(), 1);
    }

    #[test]
    fn git_worktree_location_entry_preserves_creation_intent_through_source_picker() {
        let mut browser = entry_fixture(0, 2);
        let mut view = folder_view();
        assert_eq!(enter_folder(&mut browser, &mut view), Action::Continue);
        assert_eq!(view.source_picker, Some(0));
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(enter(&mut browser, &mut view), Action::CreateNew(1));

        view.focus = 0;
        enter_folder(&mut browser, &mut view);
        press(&mut browser, &mut view, KeyCode::Esc);
        assert!(view.source_picker.is_none());
        seed_workspace(&browser, &mut view);
        view.show_workspace_tab(1);
        assert_eq!(
            execute_command(Command::Create, &mut browser, &mut view),
            Action::Continue
        );
        assert_eq!(enter(&mut browser, &mut view), Action::CreateNew(0));
        let mut browser = entry_fixture(0, 1);
        assert_eq!(
            execute_command(Command::Create, &mut browser, &mut view),
            Action::Continue
        );
    }

    #[test]
    fn git_worktree_location_entry_respects_archives_aggregate_rows_and_repeat() {
        let mut browser = entry_fixture(1, 1);
        let mut session = browser.all().remove(0);
        session.archived = true;
        browser.begin_refresh();
        browser.apply(crate::browser::Update::Page {
            generation: 2,
            source: 0,
            sessions: vec![session],
            warnings: vec![],
        });
        browser.apply(crate::browser::Update::Finished {
            generation: 2,
            source: 0,
            error: None,
        });
        let mut view = folder_view();
        assert_eq!(enter_folder(&mut browser, &mut view), Action::CreateNew(0));
        browser.include_archived = true;
        view = folder_view();
        assert_eq!(enter_folder(&mut browser, &mut view), Action::CreateNew(0));
        browser.folder = FolderFilter::All;
        view = folder_view();
        assert_eq!(enter_folder(&mut browser, &mut view), Action::Continue);
        browser.open_folder("/tmp".into());
        view = folder_view();
        assert_eq!(
            handle_key(
                &mut browser,
                &mut view,
                KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat)
            ),
            Action::Continue
        );
        assert_eq!(view.focus, 0);
    }

    async fn fixture_project_prompt(browser: &Browser) -> Option<crate::error_dialog::ErrorDialog> {
        let setup = crate::workspace::Workspace::resolve(browser.launch_folder.as_deref().unwrap())
            .await
            .unwrap()
            .unwrap()
            .setup_target()
            .unwrap();
        startup_project_prompt(setup, browser.state_path.as_deref()).unwrap()
    }

    #[tokio::test]
    async fn startup_project_requires_confirmation_and_skips_initialized_checkouts() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().join("project");
        let nested = checkout.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        crate::project::tests::git_fixture(&checkout, &["init"]);
        let marker = checkout.join(".aiproj/project");
        let mut browser = entry_fixture(0, 1);
        browser.launch_folder = Some(nested);
        let mut view = folder_view();
        view.error_dialog = fixture_project_prompt(&browser).await;
        assert!(view.error_dialog.is_some());
        assert!(!marker.exists());

        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert_eq!(
            handle_area_key(&mut browser, &mut view, key(KeyCode::Enter)),
            Action::Continue
        );
        assert!(view.error_dialog.is_none());
        assert!(!marker.exists());

        view.error_dialog = fixture_project_prompt(&browser).await;
        handle_area_key(&mut browser, &mut view, key(KeyCode::Tab));
        assert_eq!(
            handle_area_key(&mut browser, &mut view, key(KeyCode::Enter)),
            Action::ConfirmStartupProject
        );
        confirm_startup_project(&mut browser, &mut view).await;
        assert!(marker.is_file());
        assert!(fixture_project_prompt(&browser).await.is_none());
    }

    #[tokio::test]
    async fn workspace_project_menu_creates_marker_and_launches_in_selected_worktree() {
        use crate::git_discovery::{Outcome, Ownership};
        use crate::project::tests::git_fixture;

        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("project");
        let linked = temp.path().join("linked");
        std::fs::create_dir(&folder).unwrap();
        git_fixture(&folder, &["init"]);
        git_fixture(
            &folder,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "--allow-empty",
                "-m",
                "Initial",
            ],
        );
        git_fixture(
            &folder,
            &["worktree", "add", "-b", "linked", linked.to_str().unwrap()],
        );

        let mut browser = entry_fixture(0, 1);
        let nested = folder.join("nested");
        std::fs::create_dir(&nested).unwrap();
        browser.open_folder(nested.clone());
        let repository = crate::git::resolve_directory(&folder).await.unwrap();
        browser.ownership.insert(
            nested,
            Ownership {
                generation: browser.git_generation,
                outcome: Some(Outcome::Repository {
                    repository,
                    root: Some(folder.clone()),
                }),
                previous: None,
            },
        );
        let mut view = selected_workspace_view(&browser, 1);
        view.workspace.active = crate::workspace::Workspace::resolve(&folder.join("nested"))
            .await
            .unwrap();
        assert!(
            menu_entries(&browser, &view)
                .iter()
                .any(|entry| entry.command == Command::CreateProject)
        );
        view.show_workspace_tab(2);
        let entries = menu_entries(&browser, &view);
        assert!(
            entries
                .iter()
                .any(|entry| entry.command == Command::CreateProject)
        );
        assert!(
            entries
                .iter()
                .any(|entry| entry.command == Command::NewProjectSession)
        );
        view.show_workspace_tab(1);
        for control in [3, 4, 6, 7] {
            press(&mut browser, &mut view, KeyCode::Tab);
            assert_eq!(view.search_control, control);
        }
        assert_eq!(enter(&mut browser, &mut view), Action::Continue);
        assert!(view.worktree_create.is_some());
        press(&mut browser, &mut view, KeyCode::Esc);
        press(&mut browser, &mut view, KeyCode::BackTab);
        assert_eq!(
            enter(&mut browser, &mut view),
            Action::ChooseSessionWorktree
        );
        let common_dir = view
            .workspace
            .active
            .as_ref()
            .unwrap()
            .common_dir()
            .unwrap();
        let mut picker = new_session_worktree_picker(&mut browser, common_dir, &linked, false)
            .await
            .unwrap();
        assert_eq!(picker.matches.len(), 2);
        assert_eq!(picker.matches[picker.selected].path, linked);
        picker.selected = picker
            .matches
            .iter()
            .position(|w| w.path == folder)
            .unwrap();
        view.worktree_picker = Some(picker);
        assert_eq!(enter(&mut browser, &mut view), Action::CreateNew(0));
        assert_eq!(view.creation_folder.take(), Some(folder.clone()));

        browser.launch_folder = Some(folder.join("nested"));
        let state = temp.path().join("state/browser-state.json");
        let blocked = temp.path().join("blocked");
        std::fs::write(&blocked, "").unwrap();
        browser.state_path = Some(blocked.join("browser-state.json"));
        view.error_dialog = fixture_project_prompt(&browser).await;
        assert!(
            view.error_dialog
                .as_ref()
                .unwrap()
                .report()
                .contains("linked worktrees")
        );
        let startup_key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        handle_area_key(&mut browser, &mut view, startup_key(KeyCode::BackTab));
        assert_eq!(
            handle_area_key(&mut browser, &mut view, startup_key(KeyCode::Enter)),
            Action::DismissStartupProject
        );
        dismiss_startup_project(&browser, &mut view);
        assert!(
            view.error_dialog
                .as_ref()
                .unwrap()
                .report()
                .contains("Could not save")
        );

        browser.state_path = Some(state.clone());
        dismiss_startup_project(&browser, &mut view);
        assert!(view.error_dialog.is_none());
        assert!(!folder.join(".aiproj").exists());
        assert!(!linked.join(".aiproj").exists());
        let mut restarted = entry_fixture(0, 1);
        restarted.state_path = Some(state);
        for launch in [folder.clone(), linked.clone()] {
            restarted.launch_folder = Some(launch);
            assert!(fixture_project_prompt(&restarted).await.is_none());
        }
        let other = temp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        git_fixture(&other, &["init"]);
        restarted.launch_folder = Some(other);
        assert!(fixture_project_prompt(&restarted).await.is_some());

        let legacy = folder.join(".tracr-preview.toml");
        let launcher = folder.join(".aiproj/launcher");
        let command = "command = [\"preview\", \"an argument with spaces\"]\n";
        std::fs::write(&legacy, command).unwrap();
        let action = execute_command(Command::CreateProject, &mut browser, &mut view);
        assert_eq!(action, Action::CreateProject);
        handle_project_action(action, &mut browser, &mut view).await;
        assert!(folder.join(".aiproj/project").is_file());
        assert!(!linked.join(".aiproj/project").exists());
        assert!(!launcher.exists());
        assert_eq!(std::fs::read_to_string(legacy).unwrap(), command);
        assert!(view.error_dialog.is_none());
        handle_project_action(Action::CreateProject, &mut browser, &mut view).await;
        assert!(view.error_dialog.is_none());

        view.git_focus = true;
        let action = execute_command(Command::NewProjectSession, &mut browser, &mut view);
        assert_eq!(action, Action::NewProjectSession);
        handle_project_action(action, &mut browser, &mut view).await;
        let picker = view.worktree_picker.as_mut().unwrap();
        assert!(
            matches!(&picker.purpose, WorktreePurpose::ProjectSession(name) if name == "project")
        );
        assert_eq!(picker.matches.len(), 2);
        picker.selected = picker
            .matches
            .iter()
            .position(|w| w.path == linked)
            .unwrap();
        assert_eq!(enter(&mut browser, &mut view), Action::CreateNew(0));
        let path = view.creation_folder.take().unwrap();
        assert_eq!(browser.specs[0].prepare_new(&path).unwrap().cwd, linked);
        assert!(view.worktree_picker.is_none());

        browser.state_path = Some(temp.path().join("state.json"));
        view.drawer_git = true;
        view.git_focus = true;
        let shared = crate::project_transcripts::tests::write_transcript(
            &folder,
            "parent",
            "Shared question",
        );
        let original = std::fs::read_to_string(&shared).unwrap();
        assert!(
            menu_entries(&browser, &view)
                .iter()
                .any(|entry| entry.command == Command::OpenProjectTranscripts)
        );
        assert_eq!(
            execute_command(Command::OpenProjectTranscripts, &mut browser, &mut view),
            Action::OpenProjectTranscripts
        );
        open_project_transcripts(&browser, &mut view).await;
        assert_eq!(
            enter(&mut browser, &mut view),
            Action::ReadProjectTranscript
        );
        read_project_transcript(&browser, &mut view);
        assert!(
            view.error_dialog
                .as_ref()
                .unwrap()
                .report()
                .contains("Shared question")
        );
        press(&mut browser, &mut view, KeyCode::Tab);
        assert_eq!(
            enter(&mut browser, &mut view),
            Action::ChooseTranscriptWorktree
        );
        choose_transcript_worktree(&mut browser, &mut view).await;

        let picker = view.worktree_picker.as_ref().unwrap();
        assert_eq!(picker.matches.len(), 1);
        assert_eq!(picker.matches[0].path, folder);
        assert_eq!(enter(&mut browser, &mut view), Action::CreateNew(0));
        let destination = view.creation_folder.take().unwrap();
        let record = view.transcript_dialogs.continuation.take().unwrap();
        assert_eq!(record.id, "parent");
        let command = browser.specs[0].prepare_new(&destination).unwrap();
        let draft = record.prepare_draft(&destination).await.unwrap();
        assert!(draft.contains(".aiproj/transcripts/parent.md"));
        assert!(command.args.iter().all(|arg| arg != draft.as_str()));
        assert_eq!(std::fs::read_to_string(shared).unwrap(), original);
    }

    #[tokio::test]
    async fn git_worktree_entry_propagates_session_actions() {
        for picker in [false, true] {
            for count in 0..=2 {
                let (navigation, mut view) = navigation_fixture(if picker {
                    &["selected-oid", "selected-oid"]
                } else {
                    &["selected-oid"]
                })
                .await;
                let mut browser = entry_fixture(count, 1);
                for mut repository in navigation.repositories.into_values() {
                    for worktree in &mut repository.worktrees {
                        worktree.path = "/tmp".into();
                    }
                    browser.install_repository(repository);
                }
                let mut action = enter(&mut browser, &mut view);
                if picker {
                    assert_eq!(action, Action::Continue);
                    assert!(view.worktree_picker.is_some());
                    action = enter(&mut browser, &mut view);
                }
                assert_eq!(
                    action,
                    match count {
                        0 => Action::CreateNew(0),
                        1 => Action::ResumeSelected,
                        _ => Action::Continue,
                    }
                );
                assert_eq!(view.context(), if count == 2 { 1 } else { 2 });
                assert!(view.drawer_open);
            }
        }
    }

    #[tokio::test]
    async fn git_preview_renders_selected_folder_list_and_restores_original_scope() {
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, history) = fixture().await;
        select_git_fixture(&mut browser, "/repo/.git");
        let key = add_session(
            &mut browser,
            "REMOTE_PREVIEW_TARGET",
            "/worktree/src",
            "/worktree",
            "/repo/.git",
            crate::domain::RuntimeStatus::Running,
            1,
        );
        browser.folder = FolderFilter::Path("/unrelated".into());
        browser.query = "does not match".into();
        browser.reconcile(0);
        let original = (
            browser.folder.clone(),
            browser.query.clone(),
            browser.selected.clone(),
        );
        let mut view = View {
            history,
            git_focus: true,
            drawer_git: true,
            ..folder_view()
        };
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(preview_session(&browser, &view).unwrap().key, key);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(90, 20)).unwrap();
        terminal
            .draw(|frame| draw_pane(frame, frame.area(), 1, &browser, &view))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("REMOTE_PREVIEW_TARGET"));
        assert!(text.contains("/worktree/src"));
        assert!(text.contains("> "));
        let heading: String = (0..90)
            .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
            .collect();
        assert!(heading.starts_with("┌Sessions · /worktree/src"));
        assert!(heading.trim_end().ends_with('─'));
        assert_eq!(
            (
                browser.folder.clone(),
                browser.query.clone(),
                browser.selected.clone()
            ),
            original
        );
        press(&mut browser, &mut view, KeyCode::Up);
        terminal
            .draw(|frame| draw_pane(frame, frame.area(), 1, &browser, &view))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(!text.contains("REMOTE_PREVIEW_TARGET"));
        assert_eq!(
            (
                browser.folder.clone(),
                browser.query.clone(),
                browser.selected.clone()
            ),
            original
        );
    }

    #[tokio::test]
    async fn git_highlight_keeps_background_terminal() {
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, history) = fixture().await;
        let temp = tempfile::tempdir().unwrap();
        let key = add_session(
            &mut browser,
            "Preview session",
            "/worktree/src",
            "/worktree",
            "/repo/.git",
            crate::domain::RuntimeStatus::Running,
            1,
        );
        let mut view = View {
            history,
            git_focus: true,
            drawer_git: true,
            ..folder_view()
        };
        let command = crate::domain::LaunchCommand {
            executable: "/usr/bin/python3".into(),
            args: vec!["-c".into(), "import time; time.sleep(60)".into()],
            cwd: temp.path().into(),
            env: vec![("CODEX_HOME".into(), temp.path().as_os_str().to_owned())],
        };
        view.terminals
            .borrow_mut()
            .launch(&command, Some(key.clone()), "Preview".into())
            .unwrap();
        view.terminals
            .borrow_mut()
            .launch(&command, None, "Original".into())
            .unwrap();
        let original = view.terminals.borrow().active;
        browser.folder = FolderFilter::Path(temp.path().into());
        browser.reconcile(0);
        let folder = browser.folder.clone();
        let selected = browser.selected.clone();
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(
            selected_git_session(&browser, &view).unwrap().session.key,
            key
        );
        assert_eq!(view.terminals.borrow().active, original);
        assert!(!view.terminal_focused());
        assert_eq!(browser.folder, folder);
        assert_eq!(browser.selected, selected);
        press(&mut browser, &mut view, KeyCode::Up);
        assert_eq!(view.terminals.borrow().active, original);
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(view.terminals.borrow().active, original);
        press(&mut browser, &mut view, KeyCode::Esc);
        assert_eq!(view.terminals.borrow().active, original);
        view.toggle_drawer();
        assert_eq!(view.terminals.borrow().active, original);
        view.drawer_git = false;
        view.normalize_focus();
        assert_eq!(view.terminals.borrow().active, original);
        view.drawer_git = true;
        view.normalize_focus();
        view.git_sessions.borrow_mut().follow();
        view.history.follow();
        assert_eq!(view.terminals.borrow().active, original);
        view.terminals.get_mut().shutdown().await;
    }

    #[tokio::test]
    async fn git_session_rows_render_and_enter_relinks_missing_folder() {
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, history) = fixture().await;
        select_git_fixture(&mut browser, "/repo/.git");
        let key = add_session(
            &mut browser,
            "Implement login 界",
            "/worktree/src",
            "/worktree",
            "/repo/.git",
            crate::domain::RuntimeStatus::Waiting {
                approval: false,
                input: true,
            },
            1,
        );
        let mut view = View {
            history,
            git_focus: true,
            drawer_git: true,
            ..folder_view()
        };
        browser.query = "blocking query".into();
        browser.expanded.clear();
        press(&mut browser, &mut view, KeyCode::Down);
        assert!(selected_git_session(&browser, &view).is_some());
        assert!(
            !menu_entries(&browser, &view)
                .iter()
                .any(|e| e.command == Command::CreateWorktree)
        );
        assert!(
            menu_entries(&browser, &view)
                .iter()
                .any(|e| e.label == "Open session")
        );
        use unicode_width::UnicodeWidthStr;
        let mut annotation = selected_git_session(&browser, &view).unwrap();
        for status in [
            crate::domain::RuntimeStatus::Idle,
            crate::domain::RuntimeStatus::Running,
            crate::domain::RuntimeStatus::Error,
            crate::domain::RuntimeStatus::Waiting {
                approval: true,
                input: false,
            },
            crate::domain::RuntimeStatus::Waiting {
                approval: false,
                input: true,
            },
            crate::domain::RuntimeStatus::Waiting {
                approval: true,
                input: true,
            },
        ] {
            annotation.status = status;
            let spans =
                git_session_spans(&browser, &view, (0, None), &annotation, "└─ ", false, 80);
            assert_eq!(
                spans
                    .iter()
                    .find(|span| span.content.contains('└'))
                    .unwrap()
                    .style
                    .fg,
                Some(Color::White)
            );
            let line: String = spans.iter().map(|span| span.content.as_ref()).collect();
            let title_start = line.find(&annotation.session.title).unwrap();
            let column = line[..title_start].width();
            let expected = match status {
                crate::domain::RuntimeStatus::Idle => "○ Idle",
                crate::domain::RuntimeStatus::Running => "⠋ Running",
                crate::domain::RuntimeStatus::Error => "! Error",
                crate::domain::RuntimeStatus::Waiting {
                    approval: true,
                    input: true,
                } => "? Waiting",
                crate::domain::RuntimeStatus::Waiting { approval: true, .. } => "? Approval",
                _ => "? Input",
            };
            assert!(line[..title_start].ends_with(&format!("└─   {expected} · ")));
            assert_eq!(&line[title_start..], "Implement login 界  feature");
            let title_end = column + annotation.session.title.width();
            let clipped = graph_viewport(spans, 0, title_end + 2).to_string();
            assert!(clipped.trim_end().ends_with("Implement login 界"));
            let continuing: String =
                git_session_spans(&browser, &view, (0, None), &annotation, "├─ ", false, 80)
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect();
            assert_eq!(continuing, line.replace(" └─ ", " ├─ "));
            let prefix: String = view
                .history
                .session_spans(0, None)
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            assert_eq!(column, prefix.width() + 9 + expected.width());
        }
        for (width, height) in [(119, 40), (80, 24), (60, 20), (40, 16), (12, 9)] {
            let mut terminal =
                Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
            if width == 119 {
                let text: String = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|c| c.symbol())
                    .collect();
                let (_, after_title) = text
                    .split_once("└─   ? Input · Implement login 界")
                    .unwrap();
                assert!(after_title.trim_start().starts_with("feature"));
            }
        }
        assert!(matches!(
            handle_key(
                &mut browser,
                &mut view,
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
            ),
            Action::OpenRelink
        ));
        assert_eq!(view.context(), 2);
        assert_eq!(view.relink_selection.as_ref(), Some(&key));
    }

    #[tokio::test]
    async fn git_branch_enter_copies_exact_names_and_refresh_tracks_the_branch() {
        use crate::git::{RefKind, RefLabel};
        use crate::git_sessions::tests::fixture;
        let (mut browser, mut history) = fixture().await;
        select_git_fixture(&mut browser, "/repo/.git");
        let local = "feature/mark\u{202e}";
        browser
            .repositories
            .get_mut(Path::new("/repo/.git"))
            .unwrap()
            .worktrees[1]
            .branch = Some(format!("refs/heads/{local}"));
        history.set_worktrees(browser.repositories.get(Path::new("/repo/.git")), &browser);
        let labels = [
            (RefKind::Local, local),
            (RefKind::Remote, "origin/feature/one"),
            (RefKind::Remote, "origin/feature/two"),
            (RefKind::SymbolicRemote, "origin/HEAD"),
            (RefKind::Tag, "v1"),
        ]
        .map(|(kind, name)| RefLabel {
            kind,
            name: name.into(),
        });
        history.set_references(BTreeMap::from([("head".into(), labels.to_vec())]));
        let mut view = View {
            history,
            git_focus: true,
            drawer_git: true,
            ..folder_view()
        };
        for name in [local, "origin/feature/one", "origin/feature/two"] {
            press(&mut browser, &mut view, KeyCode::Char('j'));
            assert_eq!(selected_git_branch(&browser, &view).as_deref(), Some(name));
            assert_eq!(selected_commit(&browser, &view).unwrap().1, "head");
            assert!(menu_entries(&browser, &view).iter().any(|entry| {
                entry.command == Command::CopyGitBranch && entry.shortcut == "Enter"
            }));
            press(&mut browser, &mut view, KeyCode::Enter);
            assert_eq!(view.git_branch_copy_request.take().as_deref(), Some(name));
        }
        press(&mut browser, &mut view, KeyCode::Down);
        assert!(selected_git_branch(&browser, &view).is_none());
        assert_eq!(selected_commit(&browser, &view).unwrap().1, "older");
        press(&mut browser, &mut view, KeyCode::Char('k'));
        view.git_sessions.get_mut().width = Some(12);
        assert_eq!(
            selected_git_branch(&browser, &view).as_deref(),
            Some("origin/feature/two")
        );

        view.history.set_references(BTreeMap::from([
            ("head".into(), labels[..2].to_vec()),
            ("older".into(), vec![labels[2].clone()]),
        ]));
        assert_eq!(selected_commit(&browser, &view).unwrap().1, "older");
        press(&mut browser, &mut view, KeyCode::Enter);
        assert_eq!(
            view.git_branch_copy_request.take().as_deref(),
            Some("origin/feature/two")
        );

        view.history
            .set_references(BTreeMap::from([("head".into(), labels[..2].to_vec())]));
        assert_eq!(selected_commit(&browser, &view).unwrap().1, "older");
        assert!(unavailable(Command::CopyGitBranch, &browser, &view).is_some());
        execute_command(Command::CopyGitBranch, &mut browser, &mut view);
        assert!(view.git_branch_copy_request.is_none());
    }

    #[tokio::test]
    async fn git_session_enter_resumes_selected_session_in_one_step() {
        use crate::git::{RefKind, RefLabel};
        use crate::git_sessions::tests::{add_session, fixture};
        let cwd = tempfile::tempdir().unwrap();
        for status in [
            crate::domain::RuntimeStatus::Idle,
            crate::domain::RuntimeStatus::Running,
            crate::domain::RuntimeStatus::Waiting {
                approval: false,
                input: true,
            },
        ] {
            let (mut browser, mut history) = fixture().await;
            history.set_references(std::collections::BTreeMap::from([(
                "head".into(),
                vec![RefLabel {
                    kind: RefKind::Local,
                    name: "feature".into(),
                }],
            )]));
            let key = add_session(
                &mut browser,
                "Direct resume",
                cwd.path().to_str().unwrap(),
                "/worktree",
                "/repo/.git",
                status,
                1,
            );
            let mut view = View {
                history,
                git_focus: true,
                drawer_git: true,
                ..folder_view()
            };
            press(&mut browser, &mut view, KeyCode::Down);
            assert_eq!(
                selected_git_branch(&browser, &view).as_deref(),
                Some("feature")
            );
            press(&mut browser, &mut view, KeyCode::Down);
            let original = browser.folder.clone();
            let selected = browser.selected.clone();
            assert!(matches!(
                handle_key(
                    &mut browser,
                    &mut view,
                    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
                ),
                Action::ResumeSelected
            ));
            assert_eq!(view.resume_selection, Some(key));
            assert_eq!(browser.selected, selected);
            assert_eq!(browser.folder, original);
            assert_eq!(view.context(), 2);
            assert!(view.drawer_open);
        }
    }

    #[tokio::test]
    async fn git_history_renders_sessions_under_their_own_branch() {
        use crate::domain::RuntimeStatus;
        use crate::git::{RefKind, RefLabel};
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, mut history) = fixture().await;
        select_git_fixture(&mut browser, "/repo/.git");
        let repo = browser
            .repositories
            .get_mut(std::path::Path::new("/repo/.git"))
            .unwrap();
        for path in ["/detached", "/empty-detached"] {
            repo.worktrees.push(crate::git::Worktree {
                path: path.into(),
                branch: None,
                ..repo.worktrees[1].clone()
            });
        }
        for (title, cwd, root, status) in [
            ("Main session", "/repo", "/repo", RuntimeStatus::Running),
            (
                "Feature runner",
                "/worktree",
                "/worktree",
                RuntimeStatus::Running,
            ),
            (
                "Feature input",
                "/worktree/src",
                "/worktree",
                RuntimeStatus::Waiting {
                    approval: false,
                    input: true,
                },
            ),
            (
                "Detached session",
                "/detached",
                "/detached",
                RuntimeStatus::Idle,
            ),
        ] {
            add_session(&mut browser, title, cwd, root, "/repo/.git", status, 1);
        }
        history.set_references(std::collections::BTreeMap::from([(
            "head".into(),
            [
                (RefKind::Local, "feature"),
                (RefKind::Local, "docs"),
                (RefKind::Local, "release"),
                (RefKind::Local, "master"),
                (RefKind::Local, "main"),
                (RefKind::Tag, "v1"),
            ]
            .into_iter()
            .map(|(kind, name)| RefLabel {
                kind,
                name: name.into(),
            })
            .collect(),
        )]));
        let mut view = View {
            history,
            git_focus: true,
            drawer_git: true,
            folders_hidden: true,
            ..folder_view()
        };
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(119, 40)).unwrap();
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let lines: Vec<String> = terminal
            .backend()
            .buffer()
            .content
            .chunks(119)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect();
        let row = |needle: &str| {
            assert_eq!(
                lines.iter().filter(|line| line.contains(needle)).count(),
                1,
                "{needle}"
            );
            lines.iter().position(|line| line.contains(needle)).unwrap()
        };
        let docs = row("[docs]");
        assert_eq!(row("[release]"), docs + 1);
        assert_eq!(row("[tag: v1]"), docs + 2);
        let feature = row("[feature]");
        assert_eq!(feature, docs + 3);
        assert_eq!(row("Feature input"), feature + 1);
        assert!(lines[feature + 1].contains("├─"));
        assert_eq!(row("Feature runner"), feature + 2);
        assert!(lines[feature + 2].contains("└─"));
        let main = row("[main]");
        assert_eq!(main, feature + 3);
        assert_eq!(row("Main session"), main + 1);
        assert!(lines[main + 1].contains("└─"));
        let master = row("[master]");
        assert_eq!(master, main + 2);
        for index in [main + 1, feature + 1, feature + 2] {
            assert!(lines[index].contains('·'));
        }
        let detached = row("[Detached HEAD] /detached");
        assert_eq!(detached, master + 1);
        assert_eq!(row("Detached session"), detached + 1);
        assert_eq!(row("[Detached HEAD] /empty-detached"), detached + 2);
        let presentation = view.git_sessions.get_mut();
        let session = presentation
            .annotations
            .iter()
            .find(|annotation| annotation.session.title == "Detached session")
            .unwrap()
            .session
            .key
            .clone();
        assert!(presentation.select_key(
            &crate::git_sessions::Selection::Session(session.clone()),
            &mut view.history
        ));
        assert_eq!(
            selected_session_details(&browser, &view).unwrap().key,
            session
        );
        assert_eq!(
            handle_key(
                &mut browser,
                &mut view,
                KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE)
            ),
            Action::OpenRelink
        );
    }

    #[tokio::test]
    async fn subagent_groups_use_checkout_and_parent_identity_across_panes() {
        use crate::domain::{RuntimeStatus, Subagent};
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, history) = fixture().await;
        select_git_fixture(&mut browser, "/repo/.git");
        browser.open_folder("/repo".into());
        let base = "/repo/.git";
        let parent = add_session(
            &mut browser,
            "Parent conversation",
            "/repo",
            "/repo",
            base,
            RuntimeStatus::Unloaded,
            1,
        );
        let child = add_session(
            &mut browser,
            "Square spec",
            "/repo",
            "/repo",
            base,
            RuntimeStatus::Idle,
            2,
        );
        let sibling = add_session(
            &mut browser,
            "Other checkout",
            "/worktree",
            "/worktree",
            base,
            RuntimeStatus::Idle,
            3,
        );
        let grandchild = add_session(
            &mut browser,
            "Nested",
            "/repo",
            "/repo",
            base,
            RuntimeStatus::Idle,
            4,
        );
        let orphan = add_session(
            &mut browser,
            "Orphan",
            "/repo",
            "/repo",
            base,
            RuntimeStatus::Idle,
            5,
        );
        for (child, parent_id) in [
            (&child, parent.native_id.as_str()),
            (&sibling, parent.native_id.as_str()),
            (&grandchild, child.native_id.as_str()),
            (&orphan, "missing-parent"),
        ] {
            let mut session = browser.saved_session(child).unwrap();
            if child == &grandchild {
                session.attached_to_thread_id = Some(parent_id.into());
            } else {
                session.subagent = Some(Subagent {
                    parent_id: Some(parent_id.into()),
                    ..Subagent::default()
                });
            }
            session.updated_at += 10;
            browser.apply(crate::browser::Update::Page {
                generation: browser.generation,
                source: 0,
                sessions: vec![session],
                warnings: vec![],
            });
        }
        let mut view = View {
            history,
            ..folder_view()
        };
        let mut sessions_view = selected_workspace_view(&browser, 1);
        sessions_view.workspace.active = Some(crate::workspace::Workspace::for_test(
            "/repo".into(),
            Some(base.into()),
        ));
        let (ordered, families) = search_presentation(&browser, &sessions_view, true);
        let family = ordered.iter().position(|row| row.key == parent).unwrap();
        let descendants: Vec<_> = ordered
            .iter()
            .zip(families.iter())
            .skip(family + 1)
            .take_while(|(_, row)| row.depth > 0)
            .map(|(session, row)| (&session.key, row.depth))
            .collect();
        assert!(descendants.contains(&(&sibling, 1)));
        assert!(
            descendants
                .windows(2)
                .any(|pair| pair == [(&child, 1), (&grandchild, 2)])
        );
        let mut display = Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
        display
            .draw(|frame| {
                draw_workspace_sessions(
                    frame,
                    frame.area(),
                    &browser,
                    &sessions_view,
                    &mut mouse::HitMap::default(),
                )
            })
            .unwrap();
        let nested = display
            .backend()
            .buffer()
            .content
            .chunks(100)
            .map(|line| line.iter().map(|cell| cell.symbol()).collect::<String>())
            .find(|line| line.contains("Nested"))
            .unwrap();
        assert!(nested.contains("└─"), "{nested}");
        sessions_view.search_query = "Nested".into();
        let (matched, families) = search_presentation(&browser, &sessions_view, true);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].key, grandchild);
        assert_eq!(families[0].depth, 0);
        let graph = |browser: &Browser, view: &View| {
            crate::git_sessions::annotations(browser, &view.history)
                .into_iter()
                .map(|row| {
                    (
                        row.session.key,
                        row.family.depth,
                        row.family.group,
                        row.status,
                    )
                })
                .collect::<Vec<_>>()
        };
        browser.unseen_completions.insert(child.clone(), 1);
        let expanded = graph(&browser, &view);
        assert!(expanded.iter().any(|(key, depth, group, status)| {
            key == &parent
                && *depth == 0
                && group.count == 1
                && group.expanded
                && *status == RuntimeStatus::Unloaded
        }));
        assert!(
            expanded
                .iter()
                .any(|(key, depth, _, _)| key == &sibling && *depth == 0)
        );
        assert!(
            expanded
                .iter()
                .any(|(key, depth, _, _)| key == &orphan && *depth == 0)
        );
        assert!(view.folder_rows(&browser).iter().any(|row| {
            matches!(row, FolderPaneRow::Conversation { key, family, .. } if key == &parent && family.count == 1)
        }));
        assert!(
            expanded
                .iter()
                .any(|(key, depth, _, _)| key == &grandchild && *depth == 2)
        );
        let (sessions, _) = session_tree(&browser, browser.visible());
        assert!(sessions.iter().any(|session| session.key == grandchild));
        {
            let mut presentation = view.git_sessions.borrow_mut();
            presentation.sync(&browser, &view.history);
            for (key, expected) in [
                (&parent, "▾└─     Unloaded · Parent conversation [1]"),
                (&child, "▾   └─   ✓ Finished · Square spec [1]"),
                (&grandchild, "       └─   ○ Idle · Nested"),
            ] {
                let (index, annotation) = presentation
                    .annotations
                    .iter()
                    .enumerate()
                    .find(|(_, row)| &row.session.key == key)
                    .unwrap();
                let line = Line::from(git_session_spans(
                    &browser,
                    &view,
                    (0, None),
                    annotation,
                    presentation.tree_prefix(index),
                    true,
                    80,
                ));
                assert!(line.to_string().ends_with(expected), "{line}");
                if key == &child {
                    let finished = line
                        .spans
                        .iter()
                        .find(|span| span.content == "✓ Finished")
                        .unwrap();
                    assert_eq!(finished.style.fg, Some(crate::activity_animation::LAVENDER));
                }
            }
        }
        browser.subagent_groups.insert(parent.clone(), false);
        browser.selected = Some(grandchild.clone());
        let folders = view.folder_rows(&browser);
        reconcile_subagent_selection(&mut browser, &mut view, &folders);
        assert_eq!(browser.selected.as_ref(), Some(&parent));
        assert!(
            !graph(&browser, &view)
                .iter()
                .any(|(key, _, _, _)| key == &child)
        );
        assert!(
            browser
                .search_results("Square spec")
                .iter()
                .any(|session| session.key == child)
        );

        let rows = OpenSessionPicker::rows(&browser);
        let parent_index = rows
            .iter()
            .position(|row| row.session.key == parent)
            .unwrap();
        assert_eq!(
            rows[parent_index..parent_index + 4]
                .iter()
                .map(|row| (&row.session.key, row.depth, row.status, row.is_open))
                .collect::<Vec<_>>(),
            [
                (&parent, 0, RuntimeStatus::Unloaded, false),
                (&sibling, 1, RuntimeStatus::Idle, true),
                (&child, 1, RuntimeStatus::Idle, true),
                (&grandchild, 2, RuntimeStatus::Idle, true),
            ]
        );

        let mut picker_view = View {
            focus: 1,
            ..View::default()
        };
        handle_key(
            &mut browser,
            &mut picker_view,
            KeyEvent::new(KeyCode::Char('~'), KeyModifiers::ALT),
        );
        let selection = |view: &View| view.open_sessions.as_ref().unwrap().selected.clone();
        assert_eq!(selection(&picker_view), Some(parent.clone()));
        press(&mut browser, &mut picker_view, KeyCode::Down);
        assert_eq!(selection(&picker_view), Some(sibling));
        press(&mut browser, &mut picker_view, KeyCode::Down);
        assert_eq!(selection(&picker_view), Some(child.clone()));
        press(&mut browser, &mut picker_view, KeyCode::Down);
        assert_eq!(selection(&picker_view), Some(grandchild));
        press(&mut browser, &mut picker_view, KeyCode::Up);
        assert_eq!(selection(&picker_view), Some(child.clone()));
        for key in ['j', 'k', 'l'] {
            press(&mut browser, &mut picker_view, KeyCode::Char(key));
            assert_eq!(selection(&picker_view), Some(child.clone()));
        }
        let entries = menu_entries(&browser, &picker_view);
        for (label, shortcut) in [("Previous session", "Up"), ("Next session", "Down")] {
            assert!(
                entries
                    .iter()
                    .any(|entry| entry.label == label && entry.shortcut == shortcut)
            );
        }
        picker_view.bindings = bindings::Bindings::from_config(
            "config.toml".into(),
            r#"[keybindings]
"list.down" = ["j"]"#,
        )
        .unwrap();
        press(&mut browser, &mut picker_view, KeyCode::Char('j'));
        assert_ne!(selection(&picker_view), Some(child.clone()));
        press(&mut browser, &mut picker_view, KeyCode::Up);
        assert_eq!(selection(&picker_view), Some(child.clone()));
        press(&mut browser, &mut picker_view, KeyCode::Char('i'));
        assert_eq!(picker_view.info.as_ref().unwrap().session.key, child);
        press(&mut browser, &mut picker_view, KeyCode::Esc);

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 14)).unwrap();
        let mut hits = mouse::HitMap::default();
        terminal
            .draw(|frame| draw_frame(frame, &browser, &picker_view, &mut hits))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rendered: Vec<String> = buffer
            .content
            .chunks(buffer.area.width.into())
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect();
        assert!(
            rendered
                .iter()
                .any(|line| line.contains("Activity panel (4)"))
        );
        let parent_y = rendered
            .iter()
            .position(|line| line.contains("Unloaded · Parent conversation"))
            .unwrap();
        let status_column = |offset: usize, status: &str| {
            let (prefix, _) = rendered[parent_y + offset].split_once(status).unwrap();
            unicode_width::UnicodeWidthStr::width(prefix)
        };
        let root = status_column(0, "Unloaded");
        assert_eq!(status_column(1, "Idle"), root + 4);
        assert_eq!(status_column(2, "Finished"), root + 4);
        assert_eq!(status_column(3, "Idle"), root + 8);
        assert!(rendered[parent_y + 1].contains("├─   ○ Idle · Other checkout"));
        assert!(rendered[parent_y + 2].contains("└─   ✓ Finished · Square spec"));
        assert!(rendered[parent_y + 3].contains("   └─   ○ Idle · Nested"));

        let mut pointer = mouse::Router::default();
        pointer.publish(hits, &mut picker_view);
        let before_header_click = selection(&picker_view);
        pointer.dispatch(
            event::MouseEvent {
                kind: event::MouseEventKind::Down(event::MouseButton::Left),
                column: 12,
                row: (rendered
                    .iter()
                    .position(|line| line.contains("Activity panel (4)"))
                    .unwrap()
                    + 1) as u16,
                modifiers: KeyModifiers::NONE,
            },
            &mut browser,
            &mut picker_view,
        );
        assert_eq!(selection(&picker_view), before_header_click);
        for (row, key) in [(parent_y, parent), (parent_y + 2, child)] {
            pointer.dispatch(
                event::MouseEvent {
                    kind: event::MouseEventKind::Down(event::MouseButton::Left),
                    column: 12,
                    row: row as u16,
                    modifiers: KeyModifiers::NONE,
                },
                &mut browser,
                &mut picker_view,
            );
            assert_eq!(selection(&picker_view), Some(key));
        }
    }

    #[tokio::test]
    async fn git_session_tree_survives_live_status_changes_across_scroll() {
        use crate::domain::RuntimeStatus;
        use crate::git::{RefKind, RefLabel};
        use crate::git_sessions::Row;
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, mut history) = fixture().await;
        let [_, changing, _] = [
            ("Short", "/repo"),
            ("Longer 界界 name", "/worktree"),
            ("e\u{301} task", "/repo"),
        ]
        .map(|(title, root)| {
            add_session(
                &mut browser,
                title,
                root,
                root,
                "/repo/.git",
                RuntimeStatus::Idle,
                1,
            )
        });
        history.set_references(std::collections::BTreeMap::from([(
            "head".into(),
            vec![RefLabel {
                kind: RefKind::Local,
                name: "main".into(),
            }],
        )]));
        browser
            .repositories
            .get_mut(std::path::Path::new("/repo/.git"))
            .unwrap()
            .worktrees[1]
            .head = Some("older".into());
        let view = View {
            history,
            ..folder_view()
        };
        let mut presentation = view.git_sessions.borrow_mut();
        presentation.sync(&browser, &view.history);
        let session_row = |p: &crate::git_sessions::Presentation| {
            let (index, annotation) = p
                .annotations
                .iter()
                .enumerate()
                .find(|(_, a)| a.session.key == changing)
                .unwrap();
            (p.tree_prefix(index).to_owned(), annotation.status)
        };
        let (tree, _) = session_row(&presentation);
        assert_eq!(
            session_row(&presentation),
            (tree.clone(), RuntimeStatus::Idle)
        );
        assert!(
            presentation
                .rows
                .iter()
                .any(|row| matches!(row, Row::Session { heading: None, .. }))
        );

        browser.sources[0]
            .live
            .insert(changing.clone(), RuntimeStatus::Running);
        presentation.sync(&browser, &view.history);
        assert_eq!(
            session_row(&presentation),
            (tree.clone(), RuntimeStatus::Running)
        );

        presentation.selected = presentation
            .rows
            .iter()
            .position(|row| {
                matches!(
                    row,
                    Row::Session {
                        heading: Some(_),
                        ..
                    }
                )
            })
            .unwrap();
        let visible = presentation.range(1);
        let Row::Session { annotation, .. } = presentation.rows[visible.start] else {
            panic!("expected an idle branch session to be visible");
        };
        assert_eq!(
            presentation.annotations[annotation].status,
            RuntimeStatus::Idle
        );
        assert_eq!(
            session_row(&presentation),
            (tree.clone(), RuntimeStatus::Running)
        );

        browser.sources[0]
            .live
            .insert(changing.clone(), RuntimeStatus::Idle);
        presentation.sync(&browser, &view.history);
        assert_eq!(session_row(&presentation), (tree, RuntimeStatus::Idle));
    }

    #[tokio::test]
    async fn git_details_follow_selection_and_keep_focus_local() {
        let (mut browser, mut view) = navigation_fixture(&["selected-oid"]).await;
        view.git_details_visible = true;
        sync_git_details(&browser, &mut view);
        assert!(view.git_details.is_some());
        assert!(!view.modal_open());
        view.git_details.as_mut().unwrap().dialog.scroll = 5;
        sync_git_details(&browser, &mut view);
        assert_eq!(view.git_details.as_ref().unwrap().dialog.scroll, 5);
        press(&mut browser, &mut view, KeyCode::Char('i'));
        assert!(view.git_details_focused);
        assert!(view.commit_info.is_none());
        view.git_details
            .as_mut()
            .unwrap()
            .dialog
            .scroll_limit
            .set(100);
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(view.git_details.as_ref().unwrap().dialog.scroll, 6);
        assert_eq!(view.history.selected, 0);
        press(&mut browser, &mut view, KeyCode::Char('?'));
        assert!(view.help);
        press(&mut browser, &mut view, KeyCode::Esc);
        assert!(view.git_details_focused);
        for code in [KeyCode::Backspace, KeyCode::Char('i')] {
            press(&mut browser, &mut view, code);
            assert!(!view.git_details_focused);
            assert!(view.git_details_visible);
            press(&mut browser, &mut view, KeyCode::Char('i'));
        }
        view.history.rows[0].oid = Some("new-oid".into());
        sync_git_details(&browser, &mut view);
        assert_eq!(view.git_details_key.as_ref().unwrap().1, "new-oid");
        assert_eq!(view.git_details.as_ref().unwrap().dialog.scroll, 0);
        // Old asynchronous completions cannot replace a new selection's dialog.
        tokio::task::yield_now().await;
        view.git_details.as_mut().unwrap().tick().await;
        assert_eq!(view.git_details_key.as_ref().unwrap().1, "new-oid");
        view.history.rows.clear();
        sync_git_details(&browser, &mut view);
        assert!(view.git_details.is_none());
        assert!(view.git_details_key.is_none());
    }

    #[tokio::test]
    async fn git_details_follow_the_commit_for_branches_and_sessions() {
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, history) = fixture().await;
        select_git_fixture(&mut browser, "/repo/.git");
        add_session(
            &mut browser,
            "Running session",
            "/worktree/src",
            "/worktree",
            "/repo/.git",
            crate::domain::RuntimeStatus::Running,
            1,
        );
        let mut view = View {
            history,
            git_focus: true,
            drawer_git: true,
            git_details_visible: true,
            ..folder_view()
        };
        sync_git_details(&browser, &mut view);
        let commit = view.git_details_key.clone();
        view.git_details
            .as_mut()
            .unwrap()
            .key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
        view.git_details.as_mut().unwrap().dialog.scroll = 3;
        view.history
            .set_references(std::collections::BTreeMap::from([(
                "head".into(),
                vec![crate::git::RefLabel {
                    kind: crate::git::RefKind::Local,
                    name: "feature".into(),
                }],
            )]));
        {
            let mut presentation = view.git_sessions.borrow_mut();
            presentation.sync(&browser, &view.history);
            assert!(
                presentation.rows.iter().any(|row| matches!(
                    row,
                    crate::git_sessions::Row::References { anchor: 0, .. }
                ))
            );
            presentation.range(1);
        }
        // Navigate across the branch label and onto its session using real input.
        for _ in 0..10 {
            press(&mut browser, &mut view, KeyCode::Down);
            sync_git_details(&browser, &mut view);
            assert_eq!(view.git_details_key, commit);
            assert_eq!(view.git_details.as_ref().unwrap().dialog.scroll, 3);
            if selected_git_session(&browser, &view).is_some() {
                break;
            }
            view.git_sessions.borrow_mut().range(1);
        }
        assert!(selected_git_session(&browser, &view).is_some());
        sync_git_details(&browser, &mut view);
        assert_eq!(view.git_details_key, commit);
        assert_eq!(view.git_details.as_ref().unwrap().selected_tab(), 1);
        assert_eq!(view.git_details.as_ref().unwrap().dialog.scroll, 3);
        press(&mut browser, &mut view, KeyCode::Char('i'));
        assert_eq!(view.info.as_ref().unwrap().session.title, "Running session");
        press(&mut browser, &mut view, KeyCode::Esc);
        press(&mut browser, &mut view, KeyCode::Right);
        assert!(view.git_details_focused);
        assert!(worktree_unavailable(&browser, &view).is_some());
        view.git_details_visible = false;
        assert!(selected_commit(&browser, &view).is_none());
    }

    #[tokio::test]
    async fn git_details_remember_tab_across_commits_empty_rows_and_refresh() {
        let (mut browser, mut view) = navigation_fixture(&["selected-oid"]).await;
        view.git_details_visible = true;
        sync_git_details(&browser, &mut view);
        for (code, tab) in [('2', 1), ('3', 2)] {
            press(&mut browser, &mut view, KeyCode::Tab);
            press(&mut browser, &mut view, KeyCode::Char(code));
            press(&mut browser, &mut view, KeyCode::Tab);
            view.git_details.as_mut().unwrap().dialog.scroll = 7;
            view.history.rows[0].oid = Some(format!("commit-{tab}"));
            sync_git_details(&browser, &mut view);
            assert_eq!(view.git_details.as_ref().unwrap().selected_tab(), tab);
            assert_eq!(view.git_details.as_ref().unwrap().dialog.scroll, 0);
            view.history.rows[0].oid = None;
            sync_git_details(&browser, &mut view);
            assert!(view.git_details.is_none());
            view.history.rows[0].oid = Some(format!("next-{tab}"));
            sync_git_details(&browser, &mut view);
            assert_eq!(view.git_details.as_ref().unwrap().selected_tab(), tab);
            execute_command(Command::Refresh, &mut browser, &mut view);
            sync_git_details(&browser, &mut view);
            assert_eq!(view.git_details.as_ref().unwrap().selected_tab(), tab);
        }
    }

    #[tokio::test]
    async fn commit_info_shortcut_opens_modal_and_preserves_selection_on_close() {
        let (mut browser, mut view) = navigation_fixture(&["selected-oid"]).await;
        assert!(
            menu_entries(&browser, &view)
                .iter()
                .any(|entry| entry.command == Command::CommitInfo)
        );
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        handle_key(&mut browser, &mut view, key(KeyCode::Char('i')));
        assert!(view.commit_info.is_some());
        assert!(view.modal_open());
        handle_key(&mut browser, &mut view, key(KeyCode::Down));
        assert_eq!(view.history.selected, 0);
        handle_key(&mut browser, &mut view, key(KeyCode::Esc));
        assert!(view.commit_info.is_none());
        assert!(view.git_focus);
        handle_key(&mut browser, &mut view, key(KeyCode::Char('i')));
        handle_key(&mut browser, &mut view, key(KeyCode::Char('i')));
        assert!(view.commit_info.is_none());
        view.history.rows.clear();
        handle_key(&mut browser, &mut view, key(KeyCode::Char('i')));
        assert!(view.commit_info.is_none());
    }

    async fn navigation_fixture(heads: &[&str]) -> (Browser, View) {
        let mut browser = Browser::new(vec![]);
        let repository = std::path::PathBuf::from("/project/.git");
        browser.install_repository(crate::git::Repository {
            remote_name: Some("project".into()),
            common_dir: repository.clone(),
            git_dir: repository.clone(),
            worktrees: heads
                .iter()
                .enumerate()
                .map(|(i, head)| crate::git::Worktree {
                    path: if i == 0 {
                        "/project".into()
                    } else {
                        format!("/elsewhere/worktree-{i}").into()
                    },
                    head: Some((*head).into()),
                    branch: (i == 0).then(|| "refs/heads/main".into()),
                    bare: false,
                    locked: false,
                    branch_status: None,
                    prunable: false,
                })
                .collect(),
        });
        browser.expanded.clear();
        let mut view = View {
            git_focus: true,
            drawer_git: true,
            focus: 0,
            ..folder_view()
        };
        view.history.tick(Some(repository), 0, false, 10).await;
        view.history.rows = vec![crate::git::GraphRow {
            stash: None,
            oid: Some("selected-oid".into()),
            graph: String::new(),
            graph_spans: vec![],
            parents: vec![],
            subject: "Selected commit".into(),
        }];
        (browser, view)
    }

    #[tokio::test]
    async fn git_history_wraps_refs_and_scrolls_through_the_last_commit() {
        use crate::git::{RefKind, RefLabel};
        let (mut browser, mut view) = navigation_fixture(&["selected-oid"]).await;
        select_git_fixture(&mut browser, "/project/.git");
        let branches: Vec<_> = (0..10)
            .map(|i| format!("feature/branch-number-{i}"))
            .collect();
        view.history
            .set_references(std::collections::BTreeMap::from([(
                "selected-oid".into(),
                branches
                    .iter()
                    .map(|name| RefLabel {
                        kind: RefKind::Local,
                        name: name.clone(),
                    })
                    .collect(),
            )]));
        let render = |terminal: &mut Terminal<ratatui::backend::TestBackend>,
                      browser: &Browser,
                      view: &View| {
            terminal.draw(|frame| draw(frame, browser, view)).unwrap();
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        let mut wide = Terminal::new(ratatui::backend::TestBackend::new(110, 35)).unwrap();
        let text = render(&mut wide, &browser, &view);
        let subject = text.find("Selected commit").unwrap();
        assert!(
            branches
                .iter()
                .all(|name| text.find(name).unwrap() > subject)
        );

        let mut narrow = Terminal::new(ratatui::backend::TestBackend::new(48, 15)).unwrap();
        let mut seen = render(&mut narrow, &browser, &view);
        assert!(seen.contains("Selected commit"));
        assert!(!seen.contains(&branches[9]));
        for branch in &branches {
            press(&mut browser, &mut view, KeyCode::Down);
            assert_eq!(
                selected_git_branch(&browser, &view).as_deref(),
                Some(branch.as_str())
            );
            seen.push_str(&render(&mut narrow, &browser, &view));
        }
        assert!(branches.iter().all(|name| seen.contains(name)));
        assert_eq!(view.history.selected, 0);
        assert_eq!(selected_commit(&browser, &view).unwrap().1, "selected-oid");
        for _ in &branches {
            press(&mut browser, &mut view, KeyCode::Up);
        }
        assert!(selected_git_branch(&browser, &view).is_none());
        assert!(render(&mut narrow, &browser, &view).contains("Selected commit"));
    }

    #[tokio::test]
    async fn stash_selection_is_read_only_and_cannot_create_a_worktree() {
        let (mut browser, mut view) = navigation_fixture(&["selected-oid"]).await;
        view.history.rows[0].stash = Some(crate::git::Stash {
            selectors: vec!["stash@{0}".into()],
            base: "a".repeat(40),
        });
        assert!(
            worktree_unavailable(&browser, &view)
                .unwrap()
                .contains("rather than a stash")
        );
        assert!(matches!(
            execute_command(Command::GitSelectWorktree, &mut browser, &mut view),
            Action::Continue
        ));
        assert!(
            view.message
                .as_ref()
                .unwrap()
                .contains("Saved stash stash@{0}")
        );
        assert!(view.git_focus);
        assert!(view.worktree_picker.is_none());
    }

    #[tokio::test]
    async fn git_enter_reveals_linked_folder_and_enters_sessions() {
        let (mut browser, mut view) = navigation_fixture(&["other", "selected-oid"]).await;
        press(&mut browser, &mut view, KeyCode::Enter);
        assert_eq!(
            browser.folder,
            FolderFilter::Path("/elsewhere/worktree-1".into())
        );
        assert!(
            browser
                .folder_rows()
                .iter()
                .any(|row| row.filter == browser.folder)
        );
        assert!(browser.expanded.contains(std::path::Path::new("/project")));
        assert_eq!(view.context(), 1);
        assert!(view.drawer_open && view.context() == 1);
        assert!(browser.visible().is_empty());
        assert!(browser.selected.is_none());
        assert_eq!(
            view.history.rows[view.history.selected].oid.as_deref(),
            Some("selected-oid")
        );
    }

    #[tokio::test]
    async fn git_enter_chooser_confirms_cancels_and_renders() {
        let (mut browser, mut view) = navigation_fixture(&["selected-oid", "selected-oid"]).await;
        let original = browser.folder.clone();
        press(&mut browser, &mut view, KeyCode::Enter);
        assert_eq!(browser.folder, original);
        assert!(view.worktree_picker.is_some());
        for width in [40, 100] {
            let mut terminal =
                Terminal::new(ratatui::backend::TestBackend::new(width, 24)).unwrap();
            terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
            let rendered: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(rendered.contains("Choose worktree"));
            assert!(rendered.contains("/elsewhere/worktree-1"));
            assert!(rendered.contains("detached"));
            assert!(rendered.contains("/project"));
        }
        press(&mut browser, &mut view, KeyCode::Esc);
        assert!(view.worktree_picker.is_none());
        assert_eq!(browser.folder, original);
        assert!(view.git_focus);
        press(&mut browser, &mut view, KeyCode::Enter);
        press(&mut browser, &mut view, KeyCode::Char('j'));
        press(&mut browser, &mut view, KeyCode::Enter);
        assert_eq!(browser.folder, FolderFilter::Path("/project".into()));
        assert_eq!(view.context(), 1);
        assert!(view.drawer_open && view.context() == 1);
    }

    #[tokio::test]
    async fn git_enter_revalidates_chooser_and_rejects_stale_inventory() {
        let (mut browser, mut view) = navigation_fixture(&["selected-oid", "selected-oid"]).await;
        let original = browser.folder.clone();
        press(&mut browser, &mut view, KeyCode::Enter);
        let repo = browser.repositories.values_mut().next().unwrap();
        repo.worktrees[1].head = Some("changed".into());
        press(&mut browser, &mut view, KeyCode::Enter);
        assert_eq!(browser.folder, original);
        assert!(view.git_focus);
        assert!(view.message.as_ref().unwrap().contains("changed"));
        browser
            .repository_errors
            .insert("/project/.git".into(), "refreshing".into());
        press(&mut browser, &mut view, KeyCode::Enter);
        assert_eq!(browser.folder, original);
        assert!(view.message.as_ref().unwrap().contains("stale"));
        browser.repository_errors.clear();
        browser.repositories.clear();
        press(&mut browser, &mut view, KeyCode::Enter);
        assert!(view.message.as_ref().unwrap().contains("unavailable"));
    }

    #[tokio::test]
    async fn git_enter_ignores_unmatched_bare_size_limited_and_repeat_events() {
        let (mut browser, mut view) = navigation_fixture(&["other"]).await;
        let original = browser.folder.clone();
        let mut unrelated = browser.repositories.values().next().unwrap().clone();
        unrelated.common_dir = "/unrelated/.git".into();
        unrelated.worktrees[0].head = Some("selected-oid".into());
        browser.install_repository(unrelated);
        press(&mut browser, &mut view, KeyCode::Enter);
        assert!(view.message.as_ref().unwrap().contains("No worktree"));
        let repo = browser
            .repositories
            .get_mut(std::path::Path::new("/project/.git"))
            .unwrap();
        repo.worktrees[0].head = Some("selected-oid".into());
        repo.worktrees[0].bare = true;
        press(&mut browser, &mut view, KeyCode::Enter);
        assert_eq!(browser.folder, original);
        browser
            .repositories
            .get_mut(std::path::Path::new("/project/.git"))
            .unwrap()
            .worktrees[0]
            .bare = false;
        view.message = None;
        view.git_size_limited = true;
        press(&mut browser, &mut view, KeyCode::Enter);
        view.git_size_limited = false;
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat),
        );
        assert_eq!(browser.folder, original);
        assert!(view.git_focus);
        assert!(view.message.is_none());
        view.history.rows[0].oid = None;
        press(&mut browser, &mut view, KeyCode::Enter);
        assert_eq!(browser.folder, original);
    }

    #[tokio::test]
    async fn right_keeps_the_chooser_and_can_leave_git_for_sessions() {
        let (mut browser, mut view) = navigation_fixture(&["selected-oid"]).await;
        browser.select_folder(FolderFilter::Unlinked);
        view.show_workspace_tab(0);
        press(&mut browser, &mut view, KeyCode::Right);
        assert!(view.chooser_open());
        assert_eq!(browser.folder, FolderFilter::Unlinked);
        browser.open_folder("/repo".into());
        seed_workspace(&browser, &mut view);
        view.show_workspace_tab(2);
        press(&mut browser, &mut view, KeyCode::Right);
        assert_eq!(view.context(), 1);
    }

    #[test]
    fn right_expands_folders_without_opening_sessions() {
        for width in [160, 80] {
            let mut browser = entry_fixture(2, 1);
            let folder = FolderFilter::Path("/tmp".into());
            let child = FolderFilter::Path("/tmp/child".into());
            browser.open_folder("/tmp/child".into());
            browser.select_folder(folder.clone());
            browser.move_selection(1);
            let selected = browser.selected.clone().unwrap();
            let mut view = folder_view();
            view.layout_mode.set(LayoutMode::for_size(width, 24));
            press(&mut browser, &mut view, KeyCode::Left);

            let assert_still_on_folder = |browser: &Browser| {
                assert_eq!(browser.folder, folder);
                assert_eq!(browser.selected.as_ref(), Some(&selected));
            };
            press(&mut browser, &mut view, KeyCode::Right);
            assert!(view.drawer_open);
            assert_still_on_folder(&browser);
            assert!(browser.expanded.contains(std::path::Path::new("/tmp")));

            for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
                handle_key(
                    &mut browser,
                    &mut view,
                    KeyEvent::new_with_kind(KeyCode::Right, KeyModifiers::NONE, kind),
                );
                assert!(view.drawer_open);
                assert_still_on_folder(&browser);
            }

            press(&mut browser, &mut view, KeyCode::Down);
            assert_eq!(browser.folder, child);
            press(&mut browser, &mut view, KeyCode::Up);
            assert_still_on_folder(&browser);
            press(&mut browser, &mut view, KeyCode::Right);
            assert_eq!(view.context(), 0);
            assert!(view.drawer_visible());
            assert_still_on_folder(&browser);
        }
    }

    #[test]
    fn expand_action_keeps_drawer_and_left_follows_displayed_parent() {
        let left = KeyCode::Left;
        let mut browser = Browser::new(vec![]);
        browser.open_folder("/project/child/leaf".into());
        browser.select_folder(FolderFilter::Path("/project".into()));
        let mut view = folder_view();
        let press = |browser: &mut Browser, view: &mut View, code| {
            handle_key(browser, view, KeyEvent::new(code, KeyModifiers::NONE))
        };
        press(&mut browser, &mut view, left);
        assert!(!browser.expanded.contains(std::path::Path::new("/project")));
        assert!(
            browser
                .expanded
                .contains(std::path::Path::new("/project/child"))
        );
        let selected = browser.selected.clone();
        execute_command(Command::FolderRight, &mut browser, &mut view);
        assert_eq!(browser.folder, FolderFilter::Path("/project".into()));
        assert!(browser.expanded.contains(std::path::Path::new("/project")));
        assert_eq!(view.focus, 0);
        execute_command(Command::FolderRight, &mut browser, &mut view);
        assert_eq!(browser.folder, FolderFilter::Path("/project".into()));
        assert_eq!(browser.selected, selected);
        assert_eq!(view.focus, 0);
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(browser.folder, FolderFilter::Path("/project/child".into()));
        press(&mut browser, &mut view, left);
        assert_eq!(browser.folder, FolderFilter::Path("/project/child".into()));
        press(&mut browser, &mut view, left);
        assert_eq!(browser.folder, FolderFilter::Path("/project".into()));
        browser.open_folder("/project/child/leaf".into());
        browser
            .expanded
            .remove(std::path::Path::new("/project/child/leaf"));
        execute_command(Command::FolderRight, &mut browser, &mut view);
        assert!(
            browser
                .expanded
                .contains(std::path::Path::new("/project/child/leaf"))
        );
        assert_eq!(view.focus, 0);
        assert_eq!(
            browser.folder,
            FolderFilter::Path("/project/child/leaf".into())
        );
        execute_command(Command::FolderRight, &mut browser, &mut view);
        assert_eq!(view.focus, 0);
        assert_eq!(
            browser.folder,
            FolderFilter::Path("/project/child/leaf".into())
        );
        press(&mut browser, &mut view, left);
        press(&mut browser, &mut view, left);
        assert_eq!(browser.folder, FolderFilter::Path("/project/child".into()));
        browser.select_folder(FolderFilter::Path("/".into()));
        press(&mut browser, &mut view, left);
        press(&mut browser, &mut view, left);
        assert_eq!(browser.folder, FolderFilter::Path("/".into()));
        for filter in [FolderFilter::Unlinked, FolderFilter::Unknown] {
            browser.select_folder(filter.clone());
            let expanded = browser.expanded.clone();
            press(&mut browser, &mut view, left);
            execute_command(Command::FolderRight, &mut browser, &mut view);
            assert_eq!(browser.folder, filter);
            assert_eq!(browser.expanded, expanded);
            press(&mut browser, &mut view, KeyCode::Enter);
            assert_eq!(view.focus, 0);
            assert_eq!(view.focus, 0);
        }
    }

    #[test]
    fn worktree_parent_is_displayed_repository_and_enter_repeat_is_ignored() {
        let mut browser = Browser::new(vec![]);
        browser.open_folder("/project".into());
        let worktree = |path: &str| crate::git::Worktree {
            path: path.into(),
            head: None,
            branch: None,
            bare: false,
            locked: false,
            branch_status: None,
            prunable: false,
        };
        browser.install_repository(crate::git::Repository {
            remote_name: Some("project".into()),
            common_dir: "/project/.git".into(),
            git_dir: "/project/.git".into(),
            worktrees: vec![worktree("/project"), worktree("/elsewhere/feature")],
        });
        let mut view = folder_view();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        press(&mut browser, &mut view, KeyCode::Left);
        press(&mut browser, &mut view, KeyCode::Char('?'));
        view.help_selected = menu_entries(&browser, &view)
            .iter()
            .position(|entry| {
                entry.shortcut == "→" && entry.command == Command::ExpandFolderOrFocusSessions
            })
            .unwrap();
        press(&mut browser, &mut view, KeyCode::Enter);
        assert!(view.drawer_open);
        assert_eq!(browser.folder, FolderFilter::Path("/project".into()));
        handle_key(&mut browser, &mut view, key(KeyCode::Down));
        assert_eq!(browser.folder, FolderFilter::Path("/project".into()));
        // A linked checkout can still be highlighted as the starting location.
        browser.select_folder(FolderFilter::Path("/elsewhere/feature".into()));
        handle_key(&mut browser, &mut view, key(KeyCode::Left));
        assert_eq!(browser.folder, FolderFilter::Path("/project".into()));
        let expanded = browser.expanded.clone();
        handle_key(&mut browser, &mut view, key(KeyCode::Enter));
        assert!(view.chooser_open());
        assert_eq!(view.workspace.pending.take(), Some("/project".into()));
        assert_eq!(browser.expanded, expanded);
        assert_eq!(
            handle_key(
                &mut browser,
                &mut view,
                KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat)
            ),
            Action::Continue
        );
        assert!(view.workspace.pending.is_none());
        assert_eq!(browser.folder, FolderFilter::Path("/project".into()));
    }

    #[test]
    fn worktree_action_tracks_selected_repository_availability() {
        use crate::git_discovery::{Outcome, Ownership};
        let path = std::path::PathBuf::from("/project");
        let mut browser = Browser::new(vec![crate::browser::SourceSpec::Codex {
            binary: "codex".into(),
            source: crate::config::SourceConfig {
                id: crate::domain::SourceId("test".into()),
                home: "/codex".into(),
            },
        }]);
        browser.folder = FolderFilter::Path(path.clone());
        let repository = Outcome::Repository {
            repository: crate::git::Directory {
                common_dir: path.join(".git"),
                git_dir: path.join(".git"),
            },
            root: Some(path.clone()),
        };
        let mut view = selected_workspace_view(&browser, 1);
        view.workspace.active = Some(crate::workspace::Workspace::for_test(
            path.clone(),
            Some(path.join(".git")),
        ));
        for (outcome, stale, available) in [
            (None, false, false),
            (Some(Outcome::NotRepository), false, false),
            (Some(Outcome::Unavailable("offline".into())), false, false),
            (Some(repository.clone()), true, false),
            (Some(repository.clone()), false, true),
            (Some(Outcome::NotRepository), false, false),
        ] {
            browser.ownership.insert(
                path.clone(),
                Ownership {
                    generation: browser.git_generation + u64::from(stale),
                    outcome,
                    previous: Some(repository.clone()),
                },
            );
            assert_eq!(
                menu_entries(&browser, &view)
                    .iter()
                    .any(|entry| entry.command == Command::CreateWorktree),
                available
            );
            if !available {
                view.message = Some("unchanged".into());
                execute_command(Command::CreateWorktree, &mut browser, &mut view);
                assert!(view.worktree_create.is_none());
                assert_eq!(view.message.as_deref(), Some("unchanged"));
            }
        }
        browser.ownership.get_mut(&path).unwrap().outcome = Some(repository.clone());
        open_help(&browser, &mut view);
        view.help_selected = menu_entries(&browser, &view)
            .iter()
            .position(|entry| entry.command == Command::CreateWorktree)
            .unwrap();
        assert_eq!(
            menu_entries(&browser, &view)[view.help_selected].command,
            Command::CreateWorktree
        );
        browser.git_generation += 1;
        assert_eq!(
            menu_entries(&browser, &view)[view.help_selected].command,
            Command::CreateWorktree
        );
        press(&mut browser, &mut view, KeyCode::Enter);
        assert!(view.help);
        assert!(view.error_dialog.is_none());
        assert!(view.worktree_create.is_none());
        browser.ownership.get_mut(&path).unwrap().generation = browser.git_generation;
        assert!(worktree_unavailable(&browser, &view).is_none());
        press(&mut browser, &mut view, KeyCode::Esc);
        browser.folder = FolderFilter::All;
        assert!(worktree_unavailable(&browser, &view).is_some());
        browser.folder = FolderFilter::Path(path.clone());
        browser.ownership.get_mut(&path).unwrap().outcome = Some(repository);
        view.git_focus = true;
        assert!(
            !menu_entries(&browser, &view)
                .iter()
                .any(|entry| entry.command == Command::CreateWorktree)
        );
        view.git_focus = false;
        browser.specs.clear();
        assert!(
            !menu_entries(&browser, &view)
                .iter()
                .any(|entry| entry.command == Command::CreateWorktree)
        );
    }

    #[test]
    fn recovery_menu_and_shortcut_follow_availability() {
        let mut browser = Browser::new(vec![]);
        for available in [false, true, false] {
            for focus in [0, 1] {
                let mut view = if focus == 0 {
                    folder_view()
                } else {
                    View::default()
                };
                view.recovery_available = available;
                assert_eq!(
                    menu_entries(&browser, &view)
                        .iter()
                        .any(|e| e.command == Command::Recover),
                    available
                );
                assert_eq!(
                    matches!(
                        if focus == 0 && available {
                            choose_action(&mut browser, &mut view, Command::Recover)
                        } else {
                            handle_key(
                                &mut browser,
                                &mut view,
                                KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE),
                            )
                        },
                        Action::RecoverRelink
                    ),
                    available
                );
            }
        }
    }

    #[test]
    fn recovery_refresh_disables_missing_or_unreadable_state() {
        let mut view = View {
            recovery_available: true,
            ..folder_view()
        };
        assert_eq!(refresh_recovery(None, &mut view), None);
        assert!(!view.recovery_available);
        let state = tempfile::tempdir().unwrap();
        assert_eq!(
            refresh_recovery(Some(state.path()), &mut view),
            Some((0, false))
        );
        assert!(!view.recovery_available);
        std::fs::create_dir(state.path().join("folder-moves")).unwrap();
        std::fs::write(state.path().join("folder-moves/current.json"), "invalid").unwrap();
        view.recovery_available = true;
        assert_eq!(refresh_recovery(Some(state.path()), &mut view), None);
        assert!(!view.recovery_available);
        assert!(
            view.message
                .as_deref()
                .unwrap()
                .contains("Cannot inspect folder-move journal")
        );
    }

    #[tokio::test]
    async fn session_opening_uses_enter_and_ignores_alt_f() {
        use crate::git_sessions::tests::{add_session, fixture};
        let cwd = tempfile::tempdir().unwrap();
        let (mut browser, _) = fixture().await;
        let session = add_session(
            &mut browser,
            "Open mode",
            cwd.path().to_str().unwrap(),
            "/worktree",
            "/repo/.git",
            crate::domain::RuntimeStatus::Idle,
            1,
        );
        browser.open_folder(cwd.path().into());
        browser.selected = Some(session);
        let mut view = View {
            focus: 1,
            drawer_open: false,
            dialog_area: false,
            ..folder_view()
        };
        assert_eq!(
            handle_key(
                &mut browser,
                &mut view,
                KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT)
            ),
            Action::Continue
        );
        assert_eq!(enter(&mut browser, &mut view), Action::ResumeSelected);
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            assert_eq!(
                handle_key(
                    &mut browser,
                    &mut view,
                    KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, kind)
                ),
                Action::Continue
            );
        }
        view.preparing = true;
        assert_eq!(enter(&mut browser, &mut view), Action::Continue);
    }

    #[tokio::test]
    async fn drawer_background_preserves_focus_and_respects_dialogs() {
        let mut browser = Browser::new(vec![]);
        let mut view = folder_view();
        seed_workspace(&browser, &mut view);
        view.terminals.borrow_mut().active = Some(1);
        let key = KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL);
        handle_key(&mut browser, &mut view, key);
        assert_eq!(view.terminals.borrow().active, Some(1));
        assert!(view.drawer_open && view.context() == 1);
    }

    #[test]
    fn deep_search_toggle_is_keyboard_accessible_and_renders_small_terminals() {
        let mut browser = Browser::new(vec![]);
        let mut view = View {
            editing: true,
            search_query: "AltTab".into(),
            ..View::default()
        };
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        );
        assert!(browser.deep_search);
        assert_eq!(view.search_query, "AltTab");
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        );
        assert_eq!(view.search_control, 3);
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        assert!(!browser.deep_search);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| draw_search(frame, &browser, &view, &mut mouse::HitMap::default()))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("Deep search: OFF"));
        assert!(screen.contains("Enable deep search"));
        assert!(screen.contains("Space toggles"));
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert!(browser.deep_search);
        assert!(view.editing);
        for (width, height) in [(120, 35), (40, 10), (15, 5)] {
            let mut terminal =
                Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_search(frame, &browser, &view, &mut mouse::HitMap::default()))
                .unwrap();
            if width >= 40 {
                let screen: String = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect();
                assert!(screen.contains("Deep search: ON"));
            }
        }
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        );
        assert!(!view.editing);
        assert!(browser.deep_search);
    }

    #[test]
    fn escape_keeps_projects_visible_until_a_workspace_is_open() {
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        let alt = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
        handle_key(&mut browser, &mut view, alt('1'));
        assert!(view.chooser_open());
        for _ in 0..2 {
            handle_key(&mut browser, &mut view, alt('`'));
            assert!(view.open_sessions.is_some());
        }
        press(&mut browser, &mut view, KeyCode::Esc);
        assert!(view.chooser_open() && view.open_sessions.is_none());
        handle_key(&mut browser, &mut view, alt('2'));
        assert!(view.chooser_open());
        press(&mut browser, &mut view, KeyCode::Esc);
        assert!(view.chooser_open());
    }

    #[test]
    fn workspace_viewport_tracks_selection_and_invalidates_cached_results() {
        let mut browser = entry_fixture(500, 1);
        browser.enable_view_cache();
        let mut view = View::default();
        seed_workspace(&browser, &mut view);
        view.select_workspace_mode(&mut browser, 1);
        let rows = search_rows(&browser, &view);
        assert!(std::rc::Rc::ptr_eq(&rows, &search_rows(&browser, &view)));
        view.search_control = 4;
        view.search_selected = Some(rows[499].key.clone());
        let mut display = Terminal::new(ratatui::backend::TestBackend::new(100, 20)).unwrap();
        display
            .draw(|frame| {
                draw_workspace_sessions(
                    frame,
                    frame.area(),
                    &browser,
                    &view,
                    &mut mouse::HitMap::default(),
                );
            })
            .unwrap();
        assert!(view.search_offset.get() > 470);
        assert_eq!(view.search_page.borrow().starts.len(), 500);
        browser.invalidate_views();
        assert!(!std::rc::Rc::ptr_eq(&rows, &search_rows(&browser, &view)));
        view.search_query = "no match".to_owned();
        assert!(search_rows(&browser, &view).is_empty());
    }

    #[test]
    fn sessions_search_routes_printable_keys_actions_and_control_focus() {
        let mut browser = entry_fixture(2, 1);
        let mut view = View::default();
        seed_workspace(&browser, &mut view);
        view.select_workspace_mode(&mut browser, 1);
        let first = search_rows(&browser, &view)[0].key.clone();
        assert_eq!(view.search_control, 0);
        press(&mut browser, &mut view, KeyCode::Char('?'));
        assert!(view.help);
        assert!(!browser.include_archived);
        assert!(
            menu_entries(&browser, &view)
                .iter()
                .any(|e| e.command == Command::Archives)
        );
        press(&mut browser, &mut view, KeyCode::Esc);
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(view.search_selected.as_ref(), Some(&first));
        assert_eq!(view.search_control, 4);
        press(&mut browser, &mut view, KeyCode::Up);
        assert_eq!(view.search_control, 0);
        press(&mut browser, &mut view, KeyCode::Down);
        for ch in "jk/na` Q".chars() {
            press(&mut browser, &mut view, KeyCode::Char(ch));
            assert_eq!(view.search_control, 0);
        }
        assert_eq!(view.search_query, "jk/na` Q");
        press(&mut browser, &mut view, KeyCode::Tab);
        assert_eq!(view.search_control, 3);
        press(&mut browser, &mut view, KeyCode::Char(' '));
        assert!(browser.deep_search);
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        );
        assert!(browser.deep_search);
        for control in [4, 6, 0] {
            press(&mut browser, &mut view, KeyCode::Tab);
            assert_eq!(view.search_control, control);
        }
    }

    #[test]
    fn sessions_search_reserves_text_and_actions_with_custom_shortcuts() {
        let mut browser = entry_fixture(2, 1);
        let mut view = View::default();
        seed_workspace(&browser, &mut view);
        view.select_workspace_mode(&mut browser, 1);
        view.bindings = bindings::Bindings::from_config(
            "config.toml".into(),
            r#"[keybindings]
"workspace.open" = ["g", "Alt+g"]
"actions.open" = ["Alt+h"]
"#,
        )
        .unwrap();
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(view.search_control, 4);
        for _ in 0..2 {
            press(&mut browser, &mut view, KeyCode::Char('g'));
            assert_eq!(view.search_control, 0);
        }
        assert_eq!(view.search_query, "gg");
        press(&mut browser, &mut view, KeyCode::Char('?'));
        assert!(view.help);
        press(&mut browser, &mut view, KeyCode::Esc);
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT),
        );
        assert!(view.chooser_open());
    }

    #[test]
    fn sessions_search_pastes_literal_text_from_field_and_results() {
        let mut browser = entry_fixture(2, 1);
        let mut view = View::default();
        seed_workspace(&browser, &mut view);
        view.select_workspace_mode(&mut browser, 1);
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(view.search_control, 4);
        assert!(view.paste_workspace_search("how?\r\n"));
        assert_eq!(view.search_control, 0);
        assert!(view.search_selected.is_none());
        assert!(view.paste_workspace_search(" déjà vu?"));
        press(&mut browser, &mut view, KeyCode::Char('?'));
        assert!(view.help);
        assert!(!view.paste_workspace_search("under dialog"));
        press(&mut browser, &mut view, KeyCode::Esc);
        press(&mut browser, &mut view, KeyCode::Tab);
        assert!(!view.paste_workspace_search("on toggle"));
        assert_eq!(view.search_query, "how? déjà vu?");
    }

    #[tokio::test]
    async fn drawer_navigation_stays_inside_and_restores_git_selection() {
        let mut browser = Browser::new(vec![]);
        select_git_fixture(&mut browser, "/synthetic/repo");
        let mut view = folder_view();
        seed_workspace(&browser, &mut view);
        view.history
            .tick(Some("/synthetic/repo".into()), 0, false, 1)
            .await;
        view.history.selected = 7;
        view.terminals.get_mut().active = Some(7);
        for tab in [1, 2, 0] {
            handle_key(
                &mut browser,
                &mut view,
                KeyEvent::new(KeyCode::Right, KeyModifiers::ALT),
            );
            assert_eq!(view.context(), tab);
            view.toggle_drawer();
            view.toggle_drawer();
            assert_eq!(view.context(), tab);
        }
        assert_eq!(view.history.selected, 7);
    }

    #[test]
    fn workspace_controls_cycle_and_restore_without_changing_tabs() {
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        seed_workspace(&browser, &mut view);
        view.show_workspace_tab(0);
        press(&mut browser, &mut view, KeyCode::Tab);
        assert_eq!(view.context(), 0);
        assert!(view.workspace_actions_focused());
        press(&mut browser, &mut view, KeyCode::Enter);
        assert!(view.help);
        let alt = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
        handle_key(&mut browser, &mut view, alt('2'));
        assert_eq!(view.context(), 0);
        press(&mut browser, &mut view, KeyCode::Esc);
        handle_key(&mut browser, &mut view, alt('2'));
        assert_eq!(view.context(), 1);
        assert_eq!(view.search_control, 0);
        press(&mut browser, &mut view, KeyCode::Tab);
        assert_eq!(view.search_control, 3);
        press(&mut browser, &mut view, KeyCode::BackTab);
        press(&mut browser, &mut view, KeyCode::Char('x'));
        handle_key(&mut browser, &mut view, alt('3'));
        assert_eq!(view.context(), 1);
        handle_key(&mut browser, &mut view, alt('1'));
        assert!(!view.workspace_actions_focused());
        press(&mut browser, &mut view, KeyCode::BackTab);
        assert!(view.workspace_actions_focused());
        view.select_workspace_mode(&mut browser, 1); // same entry point as a tab click
        assert_eq!(view.search_query, "x");
        assert_eq!(view.search_control, 0);
        execute_command(Command::BackgroundTerminal, &mut browser, &mut view);
        assert_eq!(view.search_control, 0);
    }

    #[tokio::test]
    async fn git_ctrl_arrows_skip_sessions_and_select_only_merge_commits() {
        use crate::git_sessions::{
            Selection,
            tests::{add_session, fixture},
        };
        let (mut browser, mut history) = fixture().await;
        history.rows[0].parents.push("second-parent".into());
        let child = add_session(
            &mut browser,
            "Session at merge",
            "/repo",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Idle,
            1,
        );
        select_git_fixture(&mut browser, "/repo/.git");
        let mut view = selected_workspace_view(&browser, 2);
        view.history = history;
        let mut graph = view.git_sessions.borrow_mut();
        graph.sync(&browser, &view.history);
        assert!(graph.select_key(&Selection::Session(child.clone()), &mut view.history));
        drop(graph);
        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL);
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL);
        handle_key(&mut browser, &mut view, down);
        assert_eq!(
            view.git_sessions.borrow().session().unwrap().session.key,
            child
        );
        handle_key(&mut browser, &mut view, up);
        assert!(view.git_sessions.borrow().session().is_none());
        assert_eq!(
            view.history.rows[view.history.selected].oid.as_deref(),
            Some("head")
        );
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(
            view.git_sessions.borrow().session().unwrap().session.key,
            child
        );
    }

    #[tokio::test]
    async fn entering_git_focuses_history_and_numbered_tabs_render_inline_hints() {
        use crossterm::event::ModifierKeyCode::LeftAlt;
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        view.history
            .tick(Some("/synthetic/repo".into()), 0, false, 1)
            .await;
        select_git_fixture(&mut browser, "/synthetic/repo");
        seed_workspace(&browser, &mut view);
        view.show_workspace_tab(2);
        view.git_details_visible = true;
        view.git_details_focused = true;
        view.git_details_tab = 2;
        let alt = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
        handle_key(&mut browser, &mut view, alt('2'));
        assert!(!view.git_details_focused);
        handle_key(&mut browser, &mut view, alt('3'));
        assert!(!view.git_details_focused);
        assert_eq!(view.git_details_tab, 2);
        view.git_details_visible = true;
        press(&mut browser, &mut view, KeyCode::Tab);
        assert!(view.git_details_focused);
        press(&mut browser, &mut view, KeyCode::Esc);
        assert!(view.chooser_open());
        handle_key(&mut browser, &mut view, alt('3'));
        assert!(view.drawer_open && view.git_focus && !view.git_details_focused);

        for (width, height) in [(100, 30), (55, 15), (40, 15)] {
            let mut terminal =
                Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            for (kind, visible) in [(KeyEventKind::Press, true), (KeyEventKind::Release, false)] {
                view.workspace_modifier_input(&Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Modifier(LeftAlt),
                    KeyModifiers::ALT,
                    kind,
                )));
                terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
                let buf = terminal.backend().buffer();
                let screen: Vec<String> = buf
                    .content
                    .chunks(width as usize)
                    .map(|line| line.iter().map(|cell| cell.symbol()).collect())
                    .collect();
                let header = &screen[workspace_shell_rect(buf.area).y as usize];
                let labels = if width == 40 {
                    ["Proj", "Sess", "Git"]
                } else {
                    ["Projects", "Sessions", "Git"]
                };
                for (index, label) in labels.iter().enumerate() {
                    assert!(header.contains(label));
                    assert_eq!(
                        header.contains(&format!("{} · {label}", index + 1)),
                        visible
                    );
                }
            }
        }
    }

    #[test]
    fn direct_shortcuts_preserve_search_and_respect_unavailable_git_and_dialogs() {
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        view.terminals.get_mut().active = Some(7);
        let direct = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT | KeyModifiers::SHIFT);
        let selected = crate::domain::SessionKey {
            provider: crate::domain::ProviderId("codex".into()),
            source_id: crate::domain::SourceId("fixture".into()),
            native_id: "second-result".into(),
        };
        handle_key(&mut browser, &mut view, direct('3'));
        assert!(view.chooser_open());
        view.toggle_drawer();
        seed_workspace(&browser, &mut view);
        for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
            handle_key(
                &mut browser,
                &mut view,
                KeyEvent {
                    kind,
                    ..direct('2')
                },
            );
            assert!(view.terminal_focused());
        }
        handle_key(&mut browser, &mut view, direct('2'));
        assert!(view.drawer_open && view.context() == 1);
        view.search_query = "fixture".into();
        view.search_selected = Some(selected.clone());
        view.search_control = 4;
        handle_key(&mut browser, &mut view, direct('1'));
        assert_eq!(view.context(), 0);
        handle_key(&mut browser, &mut view, direct('3'));
        assert_eq!(view.context(), 0);
        view.toggle_drawer();
        for _ in 0..2 {
            handle_key(&mut browser, &mut view, direct('2'));
            assert_eq!(view.context(), 1);
            assert_eq!(view.search_control, 0);
            assert_eq!(view.search_query, "fixture");
            assert_eq!(view.search_selected.as_ref(), Some(&selected));
        }
        view.help = true;
        view.toggle_drawer();
        handle_key(&mut browser, &mut view, direct('1'));
        assert!(view.drawer_open && view.help);
        assert_eq!(view.context(), 1);
        for c in ['1', '2', '3'] {
            assert!(!view.workspace_mode_key(&mut browser, direct(c)));
        }
    }

    #[test]
    fn mode_keys_switch_directly_from_activity_over_workspace_and_terminal() {
        let mut browser = Browser::new(vec![]);
        select_git_fixture(&mut browser, "/synthetic/repo");
        let ctrl_shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        for origin in [None, Some(0)] {
            for (keys, modifiers) in [
                (['1', '2', '3'], ctrl_shift),
                (['1', '2', '3'], KeyModifiers::ALT),
                (['!', '@', '#'], KeyModifiers::ALT),
            ] {
                for (tab, digit) in keys.into_iter().enumerate() {
                    let mut view = View::default();
                    view.terminals.get_mut().active = Some(7);
                    seed_workspace(&browser, &mut view);
                    if let Some(origin) = origin {
                        view.show_workspace_tab(origin);
                    }
                    handle_key(
                        &mut browser,
                        &mut view,
                        KeyEvent::new(KeyCode::Char('`'), ctrl_shift),
                    );
                    assert!(view.open_sessions.is_some());
                    let mode = KeyEvent::new(KeyCode::Char(digit), modifiers);
                    handle_key(
                        &mut browser,
                        &mut view,
                        KeyEvent {
                            kind: KeyEventKind::Release,
                            ..mode
                        },
                    );
                    assert!(view.open_sessions.is_some());
                    handle_key(&mut browser, &mut view, mode);
                    assert!(view.open_sessions.is_none());
                    assert!(view.drawer_open);
                    assert_eq!(view.context(), tab);
                    assert_eq!(view.terminals.borrow().active, Some(7));
                }
            }
        }
    }

    #[test]
    fn workspace_hints_require_a_standalone_alt_and_clear_on_blur() {
        use crossterm::event::ModifierKeyCode::{LeftAlt, RightAlt};
        let mut view = View::default();
        view.show_workspace_tab(0);
        let modifier = |side, kind| {
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Modifier(side),
                KeyModifiers::ALT,
                kind,
            ))
        };
        assert!(!view.show_tab_hints());
        view.workspace_modifier_input(&modifier(LeftAlt, KeyEventKind::Press));
        view.workspace_modifier_input(&modifier(RightAlt, KeyEventKind::Press));
        view.workspace_modifier_input(&modifier(LeftAlt, KeyEventKind::Release));
        assert!(view.show_tab_hints());
        view.workspace_modifier_input(&modifier(RightAlt, KeyEventKind::Release));
        assert!(!view.show_tab_hints());
        view.workspace_modifier_input(&modifier(RightAlt, KeyEventKind::Press));
        view.workspace_modifier_input(&Event::FocusLost);
        assert!(!view.show_tab_hints());
    }

    #[test]
    fn tab_keeps_active_sessions_and_search_focus() {
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        view.terminals.borrow_mut().active = Some(1);
        for code in [KeyCode::Tab, KeyCode::BackTab, KeyCode::Left] {
            press(&mut browser, &mut view, code);
            assert!(!view.drawer_open);
            assert_eq!(view.context(), 1);
        }
        assert!(
            !menu_entries(&browser, &view)
                .iter()
                .any(|entry| entry.command == Command::CyclePane)
        );
        view.terminals.borrow_mut().active = None;
        view.editing = true;
        press(&mut browser, &mut view, KeyCode::Left);
        assert!(!view.drawer_open);
        assert!(view.editing);
        press(&mut browser, &mut view, KeyCode::Tab);
        assert!(!view.drawer_open);
        assert_ne!(view.search_control, 0);
        press(&mut browser, &mut view, KeyCode::BackTab);
        assert_eq!(view.search_control, 0);
    }

    #[tokio::test]
    async fn git_details_focus_follows_resizes_and_preserves_selection() {
        let (mut browser, mut view) = navigation_fixture(&["selected-oid"]).await;
        select_git_fixture(&mut browser, "/project/.git");
        let resize = |view: &mut View, browser: &Browser, width| {
            let panels = panel_layout(Rect::new(0, 0, width, 25), 27, view, browser, true);
            view.apply_git_layout(&panels);
            sync_git_details(browser, view);
        };
        resize(&mut view, &browser, 100);
        assert!(view.git_details_visible && !view.git_details_focused);
        let selected = view.git_details_key.clone().unwrap();
        press(&mut browser, &mut view, KeyCode::Char('z'));
        assert!(view.git_details_visible);
        press(&mut browser, &mut view, KeyCode::Tab);
        assert!(view.git_details_focused);
        resize(&mut view, &browser, 75);
        assert!(!view.git_details_focused && view.git_details.is_none());
        press(&mut browser, &mut view, KeyCode::Char('i'));
        assert!(view.commit_info.is_some());
        press(&mut browser, &mut view, KeyCode::Esc);
        assert_eq!(selected_commit(&browser, &view), Some(selected.clone()));
        resize(&mut view, &browser, 100);
        assert!(!view.git_details_focused);
        assert_eq!(view.git_details_key, Some(selected));
    }

    #[tokio::test]
    async fn git_pane_geometry_uses_available_width_and_height() {
        let (mut browser, view) = navigation_fixture(&["selected-oid"]).await;
        select_git_fixture(&mut browser, "/project/.git");
        for (width, height, details_width) in [
            (240, 80, Some(50)),
            (119, 30, Some(39)),
            (90, 30, Some(38)),
            (76, 21, Some(38)),
            (76, 20, Some(38)),
            (76, 19, None),
            (75, 24, None),
            (40, 10, None),
            (12, 4, None),
            (8, 3, None),
        ] {
            let area = Rect::new(0, 0, width, height - 2);
            let panels = panel_layout(area, height, &view, &browser, true);
            let left = panels.git.unwrap();
            if let Some(details_width) = details_width {
                let right = panels.details.unwrap();
                assert_eq!(left.x, area.x);
                assert_eq!(left.right(), right.x);
                assert_eq!(right.right(), area.right());
                assert_eq!(right.width, details_width, "terminal width {width}");
            } else {
                assert_eq!(left, area);
                assert!(panels.details.is_none());
            }
            assert!(panels.folders.is_none());
            assert!(panels.sessions.is_none());
            assert_eq!(
                panels.git_history_area().is_some(),
                left.width >= 12 && left.height >= 4
            );
            let mut terminal =
                Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
            if width >= 40 {
                let screen: String = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|c| c.symbol())
                    .collect();
                assert!(screen.contains("Projects"));
            }
        }
    }

    #[test]
    fn dialogs_and_open_sessions_are_preserved_per_area() {
        let mut browser = Browser::new(vec![]);
        let mut view = View {
            editing: true,
            search_query: "main draft".into(),
            ..View::default()
        };
        seed_workspace(&browser, &mut view);
        view.terminals.get_mut().active = Some(7);
        view.open_sessions = Some(OpenSessionPicker::default());
        view.toggle_drawer();
        assert!(!view.modal_open());
        assert!(view.open_sessions.is_none());
        view.editing = true;
        view.search_query = "drawer draft".into();
        view.search_control = 1;
        view.toggle_drawer();
        assert_eq!(view.search_query, "main draft");
        assert!(view.open_sessions.is_some());
        // Simulate a hidden operation delivering its error to its owner.
        view.select_dialog_area(true);
        view.error_dialog = Some(crate::error_dialog::ErrorDialog::information(
            "Drawer result",
            "Finished",
        ));
        view.select_dialog_area(false);
        assert!(view.error_dialog.is_none());
        assert_eq!(view.search_query, "main draft");
        view.toggle_drawer();
        assert_eq!(view.search_query, "drawer draft");
        assert_eq!(view.search_control, 1);
        assert!(view.error_dialog.is_some());
        press(&mut browser, &mut view, KeyCode::Esc);
        assert!(view.drawer_open);
        assert!(view.error_dialog.is_none());
        press(&mut browser, &mut view, KeyCode::Esc);
        assert!(!view.drawer_open);
        assert_eq!(view.search_query, "main draft");
    }

    #[test]
    fn coding_hint_and_mouse_controls_fit_the_terminal() {
        let browser = Browser::new(vec![]);
        for (width, height, shown) in [(80, 24, true), (9, 3, true), (8, 3, false), (9, 2, false)] {
            let view = View::default();
            view.terminals.borrow_mut().active = Some(1);
            let mut terminal =
                Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
            assert_eq!(
                view.terminals.borrow().area,
                Rect::new(0, 0, width, height - u16::from(height >= 4))
            );
            let buffer = terminal.backend().buffer();
            let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
            assert_eq!(text.contains("Alt+`"), shown);
            assert!(
                buffer.content[..usize::from(width * 2)]
                    .iter()
                    .all(|cell| cell.symbol() == " ")
            );
            if shown {
                let line: String = (4..9).map(|col| buffer[(col, 2)].symbol()).collect();
                assert_eq!(line, "Alt+`");
            }
        }
    }

    #[test]
    fn only_shortcut_presses_teach_the_drawer_reminder() {
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        view.toggle_drawer();
        assert!(!view.drawer_reminder.get().learned);
        let key = KeyEvent::new(KeyCode::Char('`'), KeyModifiers::ALT);
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            handle_key(&mut browser, &mut view, KeyEvent { kind, ..key });
            assert!(!view.drawer_reminder.get().learned);
        }
        handle_key(&mut browser, &mut view, key);
        assert!(view.drawer_reminder.get().learned);
    }

    #[test]
    fn drawer_reminder_expires_once_and_learning_retires_it() {
        let now = std::time::Instant::now();
        let mut reminder = DrawerReminder::default();
        assert!(!reminder.visible(now, false));
        assert!(!reminder.started);
        assert!(reminder.visible(now, true));
        assert!(!reminder.visible(now + Duration::from_secs(1), false));
        assert!(reminder.visible(now + Duration::from_secs(1), true));
        assert!(!reminder.visible(now + Duration::from_secs(2), true));
        assert!(!reminder.visible(now + Duration::from_secs(20), true));
        let mut reminder = DrawerReminder::default();
        reminder.learn();
        assert!(!reminder.visible(now, true));
        assert!(reminder.deadline.is_none());
    }

    #[test]
    fn drawer_geometry_and_rendering_follow_terminal_size() {
        let browser = Browser::new(vec![]);
        for (width, height) in [(240, 80), (160, 40), (80, 24), (40, 16)] {
            let mut view = View::default();
            let body = workspace_content(Rect::new(0, 0, width, height));
            assert!(body.width < width && body.height < height);
            let closed = panel_layout(body, height, &view, &browser, true);
            assert!(closed.folders.is_none() && closed.git.is_none() && closed.sessions.is_none());
            view.show_workspace_tab(0);
            let open = panel_layout(body, height, &view, &browser, true);
            let tree = open.folders.unwrap();
            assert_eq!(tree.width, body.width);
            assert_eq!(tree.height, body.height);
            assert!(open.sessions.is_none() && open.git.is_none());
            view.show_workspace_tab(1);
            let collapsed = panel_layout(body, height, &view, &browser, true);
            assert!(collapsed.folders.is_none());
            assert_eq!(collapsed.sessions.unwrap().y, body.y);
        }
    }

    #[test]
    fn workspace_chooser_uses_the_entire_mode_content_area() {
        let browser = Browser::new(vec![]);
        let view = folder_view();
        let body = workspace_content(Rect::new(0, 0, 144, 40));
        let panels = panel_layout(body, 40, &view, &browser, true);
        assert_eq!(panels.folders, Some(body));
        assert!(panels.sessions.is_none() && panels.git.is_none());
    }

    #[tokio::test]
    async fn confirming_workspace_opens_sessions_without_launching_a_session() {
        for count in 0..=2 {
            let mut browser = entry_fixture(count, 1);
            let mut view = folder_view();
            assert_eq!(enter(&mut browser, &mut view), Action::Continue);
            assert!(view.workspace.active.is_none());
            let path = view.workspace.pending.take().expect("selected workspace");
            workspace_modes::open(path, &mut browser, &mut view).await;
            assert!(view.drawer_open && view.context() == 1);
            assert!(view.resume_selection.is_none());
            assert!(view.creation_folder.is_none());
        }
    }

    #[test]
    fn session_scrollbar_tracks_three_line_entries_and_hides_after_resize() {
        let mut browser = entry_fixture(30, 1);
        let mut view = View::default();
        let keys: Vec<_> = browser.visible().iter().map(|s| s.key.clone()).collect();
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 12)).unwrap();
        for index in [0, 15, 29, 0] {
            browser.selected = Some(keys[index].clone());
            terminal
                .draw(|frame| draw_pane(frame, frame.area(), 1, &browser, &view))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let heading: String = (0..80).map(|x| buffer[(x, 0)].symbol()).collect();
            assert!(heading.starts_with("┏Sessions━ "));
            assert!(heading.ends_with("? Actions"));
            let thumb: Vec<_> = (2..12)
                .filter(|y| buffer[(79, *y)].fg == Color::Rgb(112, 112, 112))
                .collect();
            assert!(!thumb.is_empty());
            for y in 2..12 {
                assert_eq!(buffer[(79, y)].symbol(), "🮇");
            }
            if index == 0 {
                assert_eq!(thumb.first(), Some(&2));
            }
            let text: String = buffer.content.iter().map(|c| c.symbol()).collect();
            let selected = browser
                .visible()
                .into_iter()
                .find(|s| s.key == keys[index])
                .unwrap();
            assert!(text.contains(&selected.title));
        }
        press(&mut browser, &mut view, KeyCode::End);
        terminal
            .draw(|frame| draw_pane(frame, frame.area(), 1, &browser, &view))
            .unwrap();
        assert_eq!(
            terminal.backend().buffer()[(79, 11)].fg,
            Color::Rgb(112, 112, 112)
        );
        terminal.backend_mut().resize(80, 100);
        terminal.resize(Rect::new(0, 0, 80, 100)).unwrap();
        terminal
            .draw(|frame| draw_pane(frame, frame.area(), 1, &browser, &view))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert!((2..100).all(|y| buffer[(79, y)].symbol() == " "));
        assert_eq!(buffer[(0, 99)].symbol(), "┃");
        assert_eq!(buffer[(1, 99)].symbol(), " ");
    }

    #[test]
    fn folder_selection_stays_centered_in_both_directions() {
        let mut browser = Browser::new(vec![]);
        let path = format!(
            "/{}",
            (0..20)
                .map(|i| format!("node{i:02}"))
                .collect::<Vec<_>>()
                .join("/")
        );
        browser.open_folder(path.into());
        let view = View::default();
        let rows = browser.folder_rows();
        let last = rows.len() - 1;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(160, 9)).unwrap();
        // Eight tree rows fit below the filter heading.
        for (selected, top, cursor) in [
            (0, 0, 1),
            (3, 0, 4),
            (10, 6, 5),
            (11, 7, 5),
            (10, 6, 5),
            (last, last - 7, 8),
            (last - 1, last - 7, 7),
            (last - 2, last - 7, 6),
            (last - 3, last - 7, 5),
        ] {
            browser.folder = rows[selected].filter.clone();
            terminal
                .draw(|frame| draw_pane(frame, frame.area(), 0, &browser, &view))
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(0, cursor)].symbol(), ">");
            let first: String = (0..160).map(|x| buffer[(x, 1)].symbol()).collect();
            assert!(first.contains(&rows[top].label), "{first}");
            let thumb: Vec<_> = (1..9)
                .filter(|y| buffer[(159, *y)].fg == Color::Rgb(112, 112, 112))
                .collect();
            assert!(!thumb.is_empty());
            if selected == 0 {
                assert_eq!(thumb.first(), Some(&1));
            }
            if selected == last {
                assert_eq!(thumb.last(), Some(&8));
            }
            assert_eq!(browser.folder, rows[selected].filter);
        }
        // Resize the same selection, including zero/one usable row.
        browser.folder = rows[10].filter.clone();
        for (height, cursor) in [
            (8, Some(4)),
            (13, Some(7)),
            (5, Some(3)),
            (4, Some(2)),
            (3, Some(2)),
            (2, Some(1)),
            (1, None),
            (9, Some(5)),
        ] {
            terminal.backend_mut().resize(160, height);
            terminal.resize(Rect::new(0, 0, 160, height)).unwrap();
            terminal
                .draw(|frame| draw_pane(frame, frame.area(), 0, &browser, &view))
                .unwrap();
            if let Some(y) = cursor {
                assert_eq!(terminal.backend().buffer()[(0, y)].symbol(), ">");
            }
            assert_eq!(browser.folder, rows[10].filter);
        }
        // Collapsing the selected ancestor shortens the tree; expanding it
        // restores centering without retaining an obsolete viewport offset.
        if let FolderFilter::Path(path) = &browser.folder {
            browser.expanded.remove(path);
        }
        terminal
            .draw(|frame| draw_pane(frame, frame.area(), 0, &browser, &view))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(0, 8)].symbol(), ">");
        if let FolderFilter::Path(path) = &browser.folder {
            browser.expanded.insert(path.clone());
        }
        terminal
            .draw(|frame| draw_pane(frame, frame.area(), 0, &browser, &view))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(0, 5)].symbol(), ">");
        // A short list fits without artificial empty space above its rows.
        browser.expanded.clear();
        browser.folder = FolderFilter::Unlinked;
        terminal
            .draw(|frame| draw_pane(frame, frame.area(), 0, &browser, &view))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(0, 1)].symbol(), ">");
    }

    #[test]
    fn folder_layout_stays_stable_across_expansion_selection_and_viewport() {
        let mut browser = entry_fixture(3, 1);
        let view = folder_view();
        let body = workspace_content(Rect::new(0, 0, 160, 24));
        let layout = |browser: &Browser| panel_layout(body, 24, &view, browser, false).folders;
        assert_eq!(layout(&browser).unwrap().height, body.height);
        browser.expanded.clear();
        browser.folder = FolderFilter::Unlinked;
        assert_eq!(layout(&browser).unwrap().height, body.height);
    }

    #[test]
    fn availability_labels_and_relink_gate_follow_live_updates() {
        use crate::{
            browser::{SourceSpec, Update},
            config::SourceConfig,
            domain::*,
        };
        use std::collections::BTreeMap;
        let tmp = tempfile::tempdir().unwrap();
        let source = SourceConfig {
            id: SourceId("test".into()),
            home: tmp.path().to_owned(),
        };
        let mut browser = Browser::new(vec![SourceSpec::Codex {
            binary: "codex".into(),
            source,
        }]);
        browser.state_path = Some(tmp.path().join("state.json"));
        let session: SessionSummary = serde_json::from_value(serde_json::json!({
            "key": {"provider":"codex","source_id":"test","native_id":"one"},
            "title":"Example session", "cwd":tmp.path().join("missing"),
            "created_at":1,"updated_at":2,"archived":false,"source_kind":null,"git":null
        }))
        .unwrap();
        browser.begin_refresh();
        browser.apply(Update::Page {
            generation: 1,
            source: 0,
            sessions: vec![session.clone()],
            warnings: vec![],
        });
        browser.apply(Update::Finished {
            generation: 1,
            source: 0,
            error: None,
        });
        browser.selected = Some(session.key.clone());
        for (status, label, color) in [
            (
                RuntimeStatus::Running,
                "Running",
                crate::activity_animation::RUNNING,
            ),
            (RuntimeStatus::Idle, "Idle", Color::Rgb(255, 255, 170)),
            (
                RuntimeStatus::Waiting {
                    approval: false,
                    input: true,
                },
                "Waiting",
                Color::Rgb(255, 165, 0),
            ),
            (RuntimeStatus::Unloaded, "Unloaded", Color::Cyan),
            (RuntimeStatus::Unknown, "Status unknown", Color::Magenta),
            (RuntimeStatus::Error, "Error", Color::Red),
        ] {
            let statuses = if status == RuntimeStatus::Unloaded || status == RuntimeStatus::Unknown
            {
                BTreeMap::new()
            } else {
                BTreeMap::from([(session.key.clone(), status)])
            };
            browser.apply(Update::Live {
                poll_started: std::time::Instant::now(),
                unsaved: Default::default(),
                titles: BTreeMap::new(),
                generation: 1,
                source: 0,
                statuses,
                folders: Default::default(),
                sessions: Default::default(),
                error: (status == RuntimeStatus::Unknown).then(|| "offline".into()),
            });
            assert_eq!(browser.runtime_status(&session.key), status);
            for width in [18, 80] {
                let line = session_title(
                    &Default::default(),
                    &session,
                    browser.display_status(&session.key, status),
                    width,
                    false,
                );
                let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                assert!(text.contains(label), "{text}");
                assert_eq!(line.spans.last().unwrap().style.fg, Some(color));
            }
            let reason = relink_unavailable(&browser);
            // Activity is reviewed through the native owner when the move is opened.
            assert!(reason.is_none(), "{status:?}: {reason:?}");
            if matches!(status, RuntimeStatus::Idle | RuntimeStatus::Unloaded) {
                assert_eq!(
                    activity_color(browser.folder_activity(&crate::browser::FolderFilter::All)),
                    if status == RuntimeStatus::Idle {
                        Some(Color::Rgb(255, 255, 170))
                    } else {
                        None
                    }
                );
            }
        }
    }

    // Invoked only by the parent test in a fresh controlling terminal.
    #[test]
    #[ignore]
    fn guard_child() {
        let result = std::panic::catch_unwind(|| -> io::Result<()> {
            let mut guard = TerminalGuard::default();
            guard.activate()?;
            guard.enhanced(true)?;
            guard.stop_reporting();
            #[cfg(unix)]
            {
                // Leave the simulated quit-key releases unread, just like the
                // interval between the last input event and terminal cleanup.
                let mut fd = libc::pollfd {
                    fd: 0,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: fd is a single valid poll descriptor.
                assert_eq!(unsafe { libc::poll(&mut fd, 1, 5000) }, 1);
            }
            guard.suspend()?;
            guard.activate()?;
            #[cfg(unix)]
            {
                // Check before a second shutdown could flush the same input.
                let mut queued: libc::c_int = 0;
                // SAFETY: FIONREAD writes one integer to the supplied pointer.
                assert_eq!(unsafe { libc::ioctl(0, libc::FIONREAD, &mut queued) }, 0);
                assert_eq!(queued, 0);
            }
            guard.enhanced(true)?;
            if std::env::var("TRACR_TEST_CLEANUP").as_deref() == Ok("panic") {
                panic!("simulated failure after terminal activation");
            }
            Err(io::Error::other("simulated setup failure after activation"))
        });
        assert!(!matches!(result, Ok(Ok(()))));
    }

    #[test]
    fn setup_error_and_panic_restore_terminal() {
        let status = std::process::Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/app-server/guard_check.py"
            ))
            .arg(std::env::current_exe().unwrap())
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[cfg(test)]
mod folder_viewport_tests {
    fn folder_viewport(text: &str, offset: usize, width: usize) -> String {
        super::graph_viewport(
            vec![ratatui::text::Span::raw(text.to_owned())],
            offset,
            width,
        )
        .to_string()
    }

    #[test]
    fn ellipsis_fits_without_splitting_graphemes() {
        for (text, width, expected) in [
            ("short", 10, "short"),
            ("exact", 5, "exact"),
            ("界", 0, ""),
            ("界", 1, "…"),
            ("a界", 3, "a界"),
            ("ab界x", 4, "ab…"),
            ("ab👩‍💻xyz", 5, "ab👩‍💻…"),
            ("a\u{301}bc", 2, "a\u{301}…"),
        ] {
            assert_eq!(super::ellipsize(text.into(), width), expected);
        }
    }

    #[test]
    fn folder_activity_colors_names_without_covering_tree_and_worktree_markers() {
        use crate::browser::{FolderFilter, FolderRow, FolderStatusCounts};
        use ratatui::style::Color;
        let row = FolderRow {
            checkout: Some(crate::browser::FolderCheckout {
                repository: "/project/.git".into(),
                linked: true,
                status: None,
            }),
            has_children: false,
            filter: FolderFilter::Path("/project".into()),
            label: "◇ project *".into(),
            depth: 2,
            count: 15,
            status_counts: FolderStatusCounts {
                reviewing: 0,
                finished: 0,
                running: 1,
                idle: 2,
                waiting: 3,
                unloaded: 4,
                unknown: 4,
                error: 1,
            },
        };
        let style = super::folder_name_style(&row);
        let name = super::folder_tree_name(&super::View::default(), &row, "│  └─ ".into(), style);
        assert_eq!(
            name.spans
                .iter()
                .map(|span| (span.content.as_ref(), span.style.fg))
                .collect::<Vec<_>>(),
            [
                ("│  └─ ", Some(Color::White)),
                ("◇", Some(crate::git_render::WORKTREE_COLOR)),
                (" ", None),
                ("project", Some(super::WAITING_COLOR)),
                (" ", None),
                ("*", Some(crate::git_render::DIRTY_COLOR)),
            ],
        );
        let clipped = super::clip_folder_line(name, 11, style);
        let ellipsis = clipped.spans.last().unwrap();
        assert_eq!(ellipsis.content, "…");
        assert_eq!(ellipsis.style.fg, Some(super::WAITING_COLOR));
    }

    #[test]
    fn folder_branches_follow_displayed_hierarchy_and_collapsed_siblings() {
        use crate::browser::{FolderFilter, FolderRow};
        let row = |label: &str, depth| {
            super::FolderPaneRow::Folder(FolderRow {
                checkout: None,
                has_children: false,
                label: label.into(),
                depth,
                count: 0,
                status_counts: Default::default(),
                filter: FolderFilter::Path(std::path::PathBuf::from(label)),
            })
        };
        // The linked worktree's filesystem path is irrelevant to this hierarchy.
        let mut rows = vec![
            row("/", 0),
            row("project", 1),
            row("feature", 2),
            row("src", 3),
            row("other", 1),
            row("child", 2),
        ];
        let prefixes = super::folder_tree_prefixes(&rows);
        assert_eq!(
            prefixes,
            ["", "├─ ", "│  └─ ", "│     └─ ", "└─ ", "   └─ "]
        );
        // Clipping before the later sibling must not turn project into a corner.
        assert_eq!(&prefixes[1..3], ["├─ ", "│  └─ "]);
        rows.drain(2..4);
        assert_eq!(
            super::folder_tree_prefixes(&rows),
            ["", "├─ ", "└─ ", "   └─ "]
        );
    }

    #[test]
    fn clips_columns_without_splitting_graphemes() {
        assert_eq!(folder_viewport("ab界cd", 3, 3), " cd");
        assert_eq!(folder_viewport("ab界cd", 0, 3), "ab ");
        assert_eq!(folder_viewport("ae\u{301}z", 1, 1), "e\u{301}");
        assert_eq!(folder_viewport("a👩‍💻z", 2, 2), " z");
        assert_eq!(folder_viewport("short", 10, 4), "");
        assert_eq!(folder_viewport("short", 0, 0), "");
    }
}

#[cfg(test)]
mod graph_viewport_tests {
    use super::*;
    #[test]
    fn styled_unicode_clips_by_columns() {
        let line = graph_viewport(
            vec![
                Span::styled("ab界", Style::default().fg(Color::Cyan)),
                Span::styled("éz", Style::default().fg(Color::Yellow)),
            ],
            3,
            3,
        );
        assert_eq!(
            line.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>(),
            " éz"
        );
        assert_eq!(line.spans[0].style.fg, Some(Color::Cyan));
        assert_eq!(line.spans[1].style.fg, Some(Color::Yellow));
    }
    #[test]
    fn graph_styles_and_fixed_selection_survive_horizontal_clipping() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
        let spans = vec![
            Span::styled(
                "| * ",
                Style::default().fg(Color::Cyan).bg(Color::Rgb(40, 40, 40)),
            ),
            Span::raw("  "),
            Span::styled("[", Style::default().fg(crate::git_render::BRANCH_COLOR)),
            branch_glyph(None, &crate::git::BranchStatus::Default),
            Span::styled(
                " main ",
                Style::default().fg(crate::git_render::BRANCH_COLOR),
            ),
            Span::styled("*", Style::default().fg(crate::git_render::DIRTY_COLOR)),
            Span::styled("] ", Style::default().fg(crate::git_render::BRANCH_COLOR)),
            Span::styled("[remote: origin/main] ", Style::default().fg(Color::Cyan)),
            Span::styled("[tag: v1] ", Style::default().fg(Color::Yellow)),
            Span::raw("long subject 界界"),
        ];
        for (focused, offset, background) in [true, false].into_iter().flat_map(|focused| {
            [0, 2, 4, 20].into_iter().flat_map(move |offset| {
                [None, Some([40; 3])].map(|background| (focused, offset, background))
            })
        }) {
            terminal
                .draw(|frame| {
                    frame.render_stateful_widget(
                        List::new(vec![ListItem::new(graph_viewport(
                            spans.clone(),
                            offset,
                            36,
                        ))])
                        .block(block("Git history", true))
                        .highlight_symbol("> ")
                        .highlight_style(selection_style(focused, background)),
                        frame.area(),
                        &mut ListState::default().with_selected(Some(0)),
                    )
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let tint = (focused && background.is_some()).then_some(Color::Rgb(59, 59, 59));
            assert_eq!(buffer[(1, 1)].symbol(), ">");
            assert_eq!(buffer[(1, 1)].bg, tint.unwrap_or(Color::Reset));
            for x in 3..39 {
                assert_eq!(
                    buffer[(x, 1)].bg,
                    tint.unwrap_or_else(|| {
                        if usize::from(x - 3) + offset < 4 {
                            Color::Rgb(40, 40, 40)
                        } else {
                            Color::Reset
                        }
                    })
                );
            }
            assert!(buffer[(3, 1)].modifier.contains(if focused {
                Modifier::BOLD
            } else {
                Modifier::DIM
            }));
            assert_eq!(buffer[(39, 1)].symbol(), "┃");
            assert!(buffer.content.iter().any(|cell| cell.fg == Color::Cyan));
            if offset == 0 {
                let icon = buffer
                    .content
                    .iter()
                    .find(|cell| cell.symbol() == "⑃")
                    .unwrap();
                assert_eq!(icon.fg, Color::Red);
                assert!(icon.modifier.contains(Modifier::DIM));
                assert!(
                    buffer
                        .content
                        .iter()
                        .any(|cell| cell.symbol() == "*"
                            && cell.fg == crate::git_render::DIRTY_COLOR)
                );

                assert!(
                    buffer
                        .content
                        .iter()
                        .any(|cell| cell.symbol() == "m"
                            && cell.fg == crate::git_render::BRANCH_COLOR)
                );
            }
            if offset == 20 {
                assert!(
                    buffer
                        .content
                        .iter()
                        .any(|cell| cell.symbol() == "t" && cell.fg == Color::Yellow)
                );
            }
        }
    }
}

#[cfg(test)]
mod idle_tests {
    use super::*;
    #[test]
    fn idle_gate_does_no_repeated_work_and_wakes_for_changes_or_deadlines() {
        let now = std::time::Instant::now();
        let mut gate = IdleGate::default();
        gate.wake();
        assert!(gate.ready(now, false));
        for _ in 0..10_000 {
            assert!(!gate.ready(now, false));
        }
        assert!(gate.ready(now, true));
        assert!(!gate.ready(now, false));
        gate.deadline = Some(now + Duration::from_secs(60));
        assert!(!gate.ready(now + Duration::from_secs(59), false));
        assert!(gate.ready(now + Duration::from_secs(60), false));
        assert!(!gate.ready(now + Duration::from_secs(61), false));
        gate.wake();
        assert!(gate.ready(now, false));
    }
    #[test]
    fn watch_failure_remains_visible_alongside_transient_messages() {
        let browser = Browser::new(vec![]);
        let view = View {
            git_watch_error: Some("native notifications unavailable".into()),
            message: Some("Session returned".into()),
            ..View::default()
        };
        let message = browser_footer(&browser, &view);
        assert!(message.contains("Git auto-update unavailable — r to refresh"));
        assert!(message.contains("native notifications unavailable"));
        assert!(message.contains("Session returned"));
    }
    #[test]
    fn age_deadlines_track_displayed_text_boundaries() {
        for elapsed in [
            0, 1, 59, 60, 61, 3599, 3600, 86399, 86400, 604_799, 604_800, 2_591_999, 2_592_000,
            31_104_000, 31_535_999, 31_536_000,
        ] {
            let delay = age_delay(100, 100 + elapsed);
            let current = relative_time(100, 100 + elapsed);
            assert_eq!(
                relative_time(100, 100 + elapsed + delay as i64 - 1),
                current
            );
            assert_ne!(relative_time(100, 100 + elapsed + delay as i64), current);
        }
        assert_eq!(age_delay(i64::MAX, 0), 86_400);
    }
}

#[cfg(test)]
mod empty_sessions_tests {
    use super::*;
    use crate::{browser::SourceSpec, config::SourceConfig, domain::SourceId};
    use ratatui::backend::TestBackend;

    #[test]
    fn empty_sessions_top_align_and_keep_status_when_space_is_limited() {
        let mut browser = Browser::new(vec![SourceSpec::Codex {
            binary: "codex".into(),
            source: SourceConfig {
                id: SourceId("empty-test".into()),
                home: "/unused".into(),
            },
        }]);
        browser.folder = FolderFilter::Path("/project".into());
        let render = |browser: &Browser, width, height| {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_pane(frame, frame.area(), 1, browser, &View::default()))
                .unwrap();
            (0..height)
                .map(|y| {
                    (0..width)
                        .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };
        let lines = render(&browser, 60, 20);
        assert!(lines[0].starts_with("┏Sessions━ "));
        assert_eq!(render(&browser, 12, 4)[0], "┏Sessions━ ?");
        assert!(lines[5].contains("No sessions currently shown"));
        assert!(lines[7].contains(CREATE_SESSION_BUTTON));
        assert!(lines[8].contains("Press Enter or n"));
        for height in [14, 30, 50] {
            let resized = render(&browser, 60, height);
            assert!(resized[5].contains("No sessions currently shown"));
            for row in &resized[1..5] {
                assert!(row.chars().skip(1).take(58).all(|c| c == ' '));
            }
        }
        let status = &lines[5];
        let left = status.chars().position(|c| c == 'N').unwrap();
        let right = 60 - (left + "No sessions currently shown".len());
        assert!(left.abs_diff(right + 1) <= 1);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("Show archived sessions"))
        );
        browser.include_archived = true;
        assert!(
            !render(&browser, 60, 20)
                .join("\n")
                .contains("Show archived")
        );
        assert!(
            render(&browser, 60, 6)
                .join("\n")
                .contains("Search sessions")
        );
        let short = render(&browser, 60, 5).join("\n");
        assert!(short.contains("No sessions currently shown"));
        assert!(short.contains("Press Enter or n"));
        assert!(!short.contains("Search sessions"));
        assert!(
            render(&browser, 60, 4)
                .join("\n")
                .contains("[ n / Enter New ]")
        );
        let mut browse_only = Browser::new(vec![SourceSpec::Fixture("/unused".into())]);
        browse_only.folder = browser.folder.clone();
        assert!(
            !render(&browse_only, 60, 20)
                .join("\n")
                .contains(CREATE_SESSION_BUTTON)
        );
        let concrete_folder = std::mem::replace(&mut browser.folder, FolderFilter::Unknown);
        assert!(
            !render(&browser, 60, 20)
                .join("\n")
                .contains(CREATE_SESSION_BUTTON)
        );
        browser.folder = concrete_folder;

        browser.begin_refresh();
        let loading = render(&browser, 60, 20).join("\n");
        assert!(loading.contains("Loading sessions"));
        assert!(!loading.contains("Create new session"));
        for (width, height) in [(20, 12), (8, 4), (1, 1)] {
            render(&browser, width, height);
        }
    }
}

#[cfg(test)]
mod action_discovery_tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn press(browser: &mut Browser, view: &mut View, code: KeyCode) -> Action {
        handle_key(browser, view, KeyEvent::new(code, KeyModifiers::NONE))
    }
    fn type_query(browser: &mut Browser, view: &mut View, query: &str) {
        for c in query.chars() {
            press(browser, view, KeyCode::Char(c));
        }
    }
    fn lines(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn current_tab_actions_lead_shared_sections_and_select_first_available() {
        let browser = Browser::new(vec![]);
        for (context, section) in [(0, "Projects"), (1, "Sessions"), (2, "Git")] {
            let mut view = View {
                drawer_open: context != 1,
                drawer_git: context == 2,
                git_focus: context == 2,
                focus: if context == 1 { 1 } else { 0 },
                ..View::default()
            };
            open_help(&browser, &mut view);
            let entries = menu_entries(&browser, &view);
            assert_eq!(entries[0].group, section);
            let ranks: Vec<_> = entries
                .iter()
                .map(|entry| match entry.group {
                    name if name == section => {
                        usize::from(unavailable(entry.command, &browser, &view).is_some())
                    }
                    "Global" => 2,
                    other => panic!("Unexpected section: {other}"),
                })
                .collect();
            assert!(ranks.windows(2).all(|pair| pair[0] <= pair[1]));
            assert_eq!(
                view.help_selected,
                entries
                    .iter()
                    .position(|entry| unavailable(entry.command, &browser, &view).is_none())
                    .unwrap()
            );
            // Empty tabs still expose their local item navigation.
            if context == 1 {
                assert_eq!(entries[view.help_selected].command, Command::PreviousItem);
            }
            view.help_query = section.into();
            let expected: Vec<_> = entries
                .iter()
                .filter(|entry| {
                    format!(
                        "{} {} {} {}",
                        entry.group, entry.section, entry.label, entry.shortcut
                    )
                    .to_lowercase()
                    .contains(&section.to_lowercase())
                })
                .map(|entry| entry.command)
                .collect();
            assert_eq!(
                filtered_menu_entries(&browser, &view)
                    .iter()
                    .map(|entry| entry.command)
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }

    #[test]
    fn git_help_shows_a_one_line_branch_key_in_the_shared_pulse_phase() {
        let browser = Browser::new(vec![]);
        let start = std::time::Instant::now();
        for context in 0..3 {
            let mut view = View {
                git_focus: context == 2,
                focus: usize::from(context == 1),
                ..View::default()
            };
            open_help(&browser, &mut view);
            view.activity_animation
                .set_palette(Some(crate::activity_animation::Palette { green: None }));
            let mut terminal = Terminal::new(TestBackend::new(100, 35)).unwrap();
            for ms in [0, 520] {
                terminal
                    .draw(|frame| {
                        draw_help(frame, &browser, &view, &mut mouse::HitMap::default());
                        let deadline = view
                            .activity_animation
                            .finish(frame, start + std::time::Duration::from_millis(ms));
                        assert_eq!(deadline.is_some(), context == 2);
                    })
                    .unwrap();
                let rows = lines(&terminal);
                let key = rows
                    .iter()
                    .position(|row| row.contains("⑂ Open  ⑃ Merged  ⑃ Default branch"));
                assert_eq!(key.is_some(), context == 2);
                if let Some(y) = key {
                    let glyphs: Vec<_> = terminal
                        .backend()
                        .buffer()
                        .content
                        .chunks_exact(100)
                        .nth(y)
                        .unwrap()
                        .iter()
                        .filter(|cell| matches!(cell.symbol(), "⑂" | "⑃"))
                        .collect();
                    assert_eq!(
                        glyphs[0].fg,
                        if ms == 0 {
                            crate::activity_animation::LAVENDER
                        } else {
                            Color::Rgb(211, 190, 255)
                        }
                    );
                    assert_eq!(glyphs[1].fg, Color::Reset);
                    assert_eq!(glyphs[2].fg, Color::Red);
                    assert!(glyphs[2].modifier.contains(Modifier::DIM));
                }
            }
        }
    }

    #[test]
    fn narrow_git_help_clips_the_key_and_keeps_the_filtered_action_selected() {
        let browser = Browser::new(vec![]);
        let mut view = View {
            git_focus: true,
            ..View::default()
        };
        open_help(&browser, &mut view);
        view.help_query = "quit".into();
        let mut terminal = Terminal::new(TestBackend::new(32, 20)).unwrap();
        terminal
            .draw(|frame| draw_help(frame, &browser, &view, &mut mouse::HitMap::default()))
            .unwrap();
        let rows = lines(&terminal);
        assert!(rows.iter().any(|row| row.contains("⑂ Open  ⑃ Merged  ⑃")));
        assert!(!rows.iter().any(|row| row.contains("Default branch")));
        let selected = filtered_menu_entries(&browser, &view);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].command, Command::Quit);
        assert!(
            rows.iter()
                .any(|row| row.contains(&format!("> {}", selected[0].shortcut)))
        );
    }

    #[test]
    fn two_sections_render_and_filter_without_orphaned_dividers() {
        let browser = Browser::new(vec![]);
        for (width, height) in [(100, 35), (36, 20)] {
            let mut view = View::default();
            open_help(&browser, &mut view);
            // Keep both groups visible together even in the narrow layout.
            view.help_entries
                .as_mut()
                .unwrap()
                .retain(|entry| matches!(entry.command, Command::Info | Command::Quit));
            view.help_selected = 0;
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_help(frame, &browser, &view, &mut mouse::HitMap::default()))
                .unwrap();
            let text = lines(&terminal).join("\n");
            assert!(text.contains("Sessions") && text.contains("Global"));
            assert!(
                text.lines()
                    .any(|line| line.contains(" ───") && !line.contains("Actions & shortcuts"))
            );
            assert!(!text.contains("General"));
            for (query, heading, absent) in [
                ("Global", "Global", "Sessions"),
                ("information", "Sessions", "Global"),
            ] {
                view.help_query = query.into();
                assert_eq!(filtered_menu_entries(&browser, &view).len(), 1);
                terminal
                    .draw(|frame| draw_help(frame, &browser, &view, &mut mouse::HitMap::default()))
                    .unwrap();
                let text = lines(&terminal).join("\n");
                assert!(text.contains(heading));
                assert!(
                    filtered_menu_entries(&browser, &view)
                        .iter()
                        .all(|entry| entry.group != absent)
                );
                assert!(
                    !text
                        .lines()
                        .any(|line| line.contains(" ───") && !line.contains("Actions & shortcuts"))
                );
            }
        }
    }

    #[test]
    fn availability_changes_do_not_reorder_open_menu() {
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        view.toggle_drawer();
        open_help(&browser, &mut view);
        let entries = menu_entries(&browser, &view);
        view.help_selected = entries
            .iter()
            .position(|entry| entry.command == Command::FolderFocus)
            .unwrap();
        assert!(unavailable(Command::FolderFocus, &browser, &view).is_some());
        browser.focus_root = Some("/synthetic".into());
        assert!(unavailable(Command::FolderFocus, &browser, &view).is_none());
        let updated = menu_entries(&browser, &view);
        assert_eq!(
            updated
                .iter()
                .map(|entry| entry.command)
                .collect::<Vec<_>>(),
            entries
                .iter()
                .map(|entry| entry.command)
                .collect::<Vec<_>>()
        );
        assert_eq!(updated[view.help_selected].command, Command::FolderFocus);
        open_help(&browser, &mut view);
        let reopened = menu_entries(&browser, &view);
        let zoom = reopened
            .iter()
            .position(|entry| entry.command == Command::FolderFocus)
            .unwrap();
        assert!(reopened[zoom].shortcut.is_empty());
        assert_eq!(reopened[zoom].label, "Zoom out of folder");
        assert!(
            reopened
                .iter()
                .all(|entry| entry.command != Command::Create)
        );
    }

    #[test]
    fn searching_matches_terms_shortcuts_and_executes_original_action() {
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        press(&mut browser, &mut view, KeyCode::Char('?'));
        type_query(&mut browser, &mut view, "GENERAL ARCHIVED");
        let entries = filtered_menu_entries(&browser, &view);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].command, Command::Archives);
        press(&mut browser, &mut view, KeyCode::Enter);
        assert!(!view.help);
        assert!(browser.include_archived);
        open_help(&browser, &mut view);
        assert!(view.help_query.is_empty());
        assert!(
            unavailable(
                menu_entries(&browser, &view)[view.help_selected].command,
                &browser,
                &view,
            )
            .is_none()
        );
        view.help = false;
        view.toggle_drawer();
        open_help(&browser, &mut view);
        press(&mut browser, &mut view, KeyCode::Char('/'));
        assert_eq!(view.help_query, "/");
        assert!(
            filtered_menu_entries(&browser, &view)
                .iter()
                .any(|entry| entry.command == Command::Search)
        );
        press(&mut browser, &mut view, KeyCode::Backspace);
        type_query(&mut browser, &mut view, "Shift-Tab");
        assert_eq!(
            filtered_menu_entries(&browser, &view)[0].command,
            Command::CyclePaneBack
        );
        press(&mut browser, &mut view, KeyCode::Backspace);
        assert_eq!(view.help_query, "Shift-Ta");
        press(&mut browser, &mut view, KeyCode::Esc);
        assert!(view.help);
        assert!(view.help_query.is_empty());
        assert_eq!(view.help_selected, 0);
        assert_eq!(
            filtered_menu_entries(&browser, &view).len(),
            menu_entries(&browser, &view).len()
        );
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Repeat),
        );
        assert!(view.help);
        press(&mut browser, &mut view, KeyCode::Esc);
        assert!(!view.help);
    }

    #[test]
    fn typing_returns_focus_to_the_first_filtered_action() {
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        open_help(&browser, &mut view);
        type_query(&mut browser, &mut view, "session");
        assert!(filtered_menu_entries(&browser, &view).len() > 1);
        press(&mut browser, &mut view, KeyCode::Down);
        assert_eq!(view.help_selected, 1);
        press(&mut browser, &mut view, KeyCode::Tab);
        assert_eq!(view.help_control, 1);
        type_query(&mut browser, &mut view, "s");
        assert_eq!(view.help_query, "sessions");
        assert_eq!(view.help_selected, 0);
        assert_eq!(view.help_control, 0);
        press(&mut browser, &mut view, KeyCode::Tab);
        press(&mut browser, &mut view, KeyCode::Char(' '));
        assert!(!view.help);
    }

    #[test]
    fn empty_results_and_disabled_actions_cannot_run() {
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        open_help(&browser, &mut view);
        type_query(&mut browser, &mut view, "jkzzzz");
        assert_eq!(view.help_query, "jkzzzz");
        for code in [
            KeyCode::Down,
            KeyCode::End,
            KeyCode::PageDown,
            KeyCode::Enter,
        ] {
            assert_eq!(press(&mut browser, &mut view, code), Action::Continue);
            assert!(view.help);
        }
        let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
        terminal
            .draw(|frame| draw_help(frame, &browser, &view, &mut mouse::HitMap::default()))
            .unwrap();
        assert!(lines(&terminal).join("\n").contains("No matching actions"));
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        assert!(view.help_query.is_empty());
        for c in "create new".chars() {
            press(&mut browser, &mut view, KeyCode::Char(c));
        }
        let entries = filtered_menu_entries(&browser, &view);
        assert_eq!(entries.len(), 1);
        assert!(unavailable(entries[0].command, &browser, &view).is_some());
        press(&mut browser, &mut view, KeyCode::Enter);
        assert!(view.help);
        // Refreshing underlying state cannot change the identity of filtered entries.
        browser.include_archived = true;
        assert_eq!(
            filtered_menu_entries(&browser, &view)[0].command,
            entries[0].command
        );
    }

    #[tokio::test]
    async fn hints_follow_focus_without_footer_rows_and_status_is_conditional() {
        let mut browser = Browser::new(vec![]);
        select_git_fixture(&mut browser, "/synthetic/repo");
        let mut view = View::default();
        view.history
            .tick(Some("/synthetic/repo".into()), 0, false, 1)
            .await;
        for (width, height) in [(160, 40), (100, 60), (80, 24), (40, 16)] {
            for focus in 0..3 {
                view.show_workspace_tab(focus);
                view.drawer_git = focus == 2;
                view.normalize_focus();
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                view.message = Some("Refreshed".into());
                terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
                let shell = workspace_shell_rect(terminal.backend().buffer().area);
                let rows = lines(&terminal);
                let footer = &rows[usize::from(shell.bottom() - 1)];
                assert!(footer.contains("Refreshed") && footer.contains("? Actions"));
                assert_eq!(view.actions_hit.get().right(), shell.right() - 1);
                assert_eq!(view.actions_hit.get().y, shell.bottom() - 1);
            }
        }
        assert!(browser_footer(&browser, &View::default()).is_empty());
    }

    #[test]
    fn drawer_switch_preserves_each_action_menu_filter() {
        let browser = Browser::new(vec![]);
        let mut view = View::default();
        view.terminals.get_mut().active = Some(7);
        open_help(&browser, &mut view);
        view.help_query = "session".into();
        view.toggle_drawer();
        assert!(!view.help);
        open_help(&browser, &mut view);
        view.help_query = "folder".into();
        view.toggle_drawer();
        assert!(view.help);
        assert_eq!(view.help_query, "session");
        view.toggle_drawer();
        assert!(view.help);
        assert_eq!(view.help_query, "folder");
    }

    #[test]
    fn border_hints_fit_rails_and_leave_git_markers_intact() {
        for (width, height) in [(1, 20), (40, 1), (8, 4), (30, 10)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_action_hint(frame, frame.area(), false, false, &View::default()))
                .unwrap();
            assert!(lines(&terminal).last().unwrap().contains('?'));
        }
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(Paragraph::new(" ↓ "), Rect::new(36, 9, 3, 1));
                draw_action_hint(frame, frame.area(), false, true, &View::default());
            })
            .unwrap();
        let rows = lines(&terminal);
        assert!(rows[9].contains("? Actions"));
        assert_eq!(terminal.backend().buffer()[(37, 9)].symbol(), "↓");
        terminal
            .draw(|frame| draw_action_hint(frame, frame.area(), true, false, &View::default()))
            .unwrap();
        assert!(lines(&terminal)[9].contains("Ctrl+B Browser"));
    }
}
