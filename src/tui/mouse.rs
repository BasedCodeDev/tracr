//! Mouse routing uses only geometry and identities from the last completed draw.
use super::{Action, FolderFilter, FolderPaneRow};
use super::{Browser, Command, View, execute_command};
use crate::domain::SessionKey;
use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind as Kind};
use ratatui::layout::Rect;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Session(SessionKey),
    TerminalRow(u64),
    CreateSession(FolderFilter),
    Folder(FolderFilter),
    Project(PathBuf),
    FolderTerminals(PathBuf),
    Child(FolderFilter, SessionKey),
    Disclosure(FolderFilter),
    Subagents(Box<Target>),
    Git(PathBuf, crate::git_sessions::Selection, usize),
    Divider(Rect),
    GitPane,
    GitDetails,
    FolderPane,
    Drawer,
    WorkspaceTab(usize),
    Search(SessionKey),
    Menu(Command),
    Worktree(PathBuf),
    ProjectTranscript(PathBuf),
    OpenSession(SessionKey),
    HistorySession(SessionKey),
    RecoverySession(SessionKey),
    Source(usize),
    Tab(usize),
    CommitHash(String),
    WorkingChange(PathBuf, super::working_changes::RowKey),
    Path(PathBuf, bool),
    PreviewCommand(bool),
    GitCommand(Command),
    Terminal(u64),
    Preview(SessionKey),
    Actions,
    Bindings,
    Dialog(super::DialogOwner, crate::modal::Control, u64),
    Barrier,
}

pub(super) fn folder_target(row: &FolderPaneRow) -> Target {
    match row {
        FolderPaneRow::OpenTerminals { folder, .. } => Target::FolderTerminals(folder.clone()),
        FolderPaneRow::Folder(folder) => Target::Folder(folder.filter.clone()),
        FolderPaneRow::Conversation { group, key, .. } => Target::Child(group.clone(), key.clone()),
    }
}

#[derive(Default)]
pub(crate) struct HitMap {
    targets: Vec<(Rect, Target)>,
    regions: Vec<(Rect, Surface, crate::scrollbar::Metrics)>,
    pub(super) offsets: Offsets,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Surface {
    Dialog(super::DialogOwner),
    PreviewOutput,
    Details,
    WorkingChanges,
    Bindings,
    Folders,
    Projects,
    Git,
    Sessions,
    Menu,
    Search,
    Source,
    OpenSessions,
    SessionHistory,
    SessionRecovery,
    Worktrees,
    ProjectTranscripts,
    Paths,
}
#[derive(Clone, Default)]
pub struct Offsets(Vec<(Surface, usize)>);
impl Offsets {
    pub(super) fn get(&self, s: Surface) -> Option<usize> {
        self.0.iter().find(|(id, _)| *id == s).map(|(_, v)| *v)
    }
    pub(super) fn remove(&mut self, surface: Surface) {
        self.0.retain(|(s, _)| *s != surface);
    }
    fn set(&mut self, s: Surface, top: usize) {
        self.0.retain(|(id, _)| *id != s);
        self.0.push((s, top));
    }
}
#[derive(Clone, Copy)]
pub(super) struct ListViewport {
    body: Rect,
    track: Rect,
    surface: Surface,
    symbol: &'static str,
}

impl ListViewport {
    pub(super) fn new(body: Rect, track: Rect, surface: Surface) -> Self {
        Self {
            body,
            track,
            surface,
            symbol: "> ",
        }
    }

    pub(super) fn with_symbol(mut self, symbol: &'static str) -> Self {
        self.symbol = symbol;
        self
    }
}

impl HitMap {
    pub(super) fn bar(
        &mut self,
        frame: &mut ratatui::Frame,
        viewport: ListViewport,
        total: usize,
        visible: usize,
        top: usize,
    ) {
        let ListViewport {
            body,
            track,
            surface,
            ..
        } = viewport;
        let m = crate::scrollbar::Metrics::new(track, total, visible, top);
        self.surface(body, surface, m);
        crate::scrollbar::draw(frame, track, total, visible, top);
    }
    /// Draw the wheel-controlled window without moving the list's keyboard cursor.
    /// Only the two boundary items can require clipping.
    pub(super) fn manual_list(
        &mut self,
        frame: &mut ratatui::Frame,
        viewport: ListViewport,
        items: &[ratatui::widgets::ListItem],
        selected: Option<usize>,
        style: ratatui::style::Style,
        target: impl Fn(usize) -> Option<Target>,
    ) -> bool {
        use ratatui::{
            buffer::Buffer,
            widgets::{HighlightSpacing, List, ListState, StatefulWidget},
        };
        let ListViewport { body, surface, .. } = viewport;
        let Some(top) = self.offsets.get(surface) else {
            return false;
        };
        let lines = crate::scrollbar::ListLines::new(items);
        let height = usize::from(body.height);
        let top = top.min(lines.total().saturating_sub(height));
        if body.is_empty() {
            return true;
        }
        let first = lines.item_at(top);
        for (i, item) in items.iter().enumerate().skip(first) {
            let start = lines.top(i);
            if start >= top + height {
                break;
            }
            let skip = top.saturating_sub(start);
            let y = start.saturating_sub(top);
            let count = (item.height() - skip).min(height - y);
            let rect = Rect::new(body.x, body.y + y as u16, body.width, count as u16);
            let list = List::new([item.clone()])
                .highlight_spacing(if selected.is_some() {
                    HighlightSpacing::Always
                } else {
                    HighlightSpacing::Never
                })
                .highlight_symbol(viewport.symbol)
                .highlight_style(style);
            let mut state = ListState::default().with_selected((selected == Some(i)).then_some(0));
            if count == item.height() {
                frame.render_stateful_widget(list, rect, &mut state);
            } else {
                let local = Rect::new(
                    0,
                    0,
                    rect.width,
                    item.height().min(u16::MAX as usize) as u16,
                );
                let mut buffer = Buffer::empty(local);
                list.render(local, &mut buffer, &mut state);
                for row in 0..rect.height {
                    for col in 0..rect.width {
                        frame.buffer_mut()[(rect.x + col, rect.y + row)]
                            .clone_from(&buffer[(col, skip as u16 + row)]);
                    }
                }
            }
            if let Some(t) = target(i) {
                self.add(rect, t);
            }
        }
        self.bar(frame, viewport, lines.total(), height, top);
        true
    }
    pub(super) fn surface(&mut self, body: Rect, s: Surface, m: crate::scrollbar::Metrics) {
        if m.max > 0 && !body.is_empty() {
            self.regions.push((body.union(m.track), s, m));
        }
    }
}

impl HitMap {
    pub(super) fn add(&mut self, rect: Rect, target: Target) {
        if !rect.is_empty() {
            self.targets.push((rect, target));
        }
    }

    pub(crate) fn commit_tab(&mut self, area: Rect, tab: usize) {
        self.add(area, Target::Tab(tab));
    }

    pub(crate) fn commit_hash(&mut self, area: Rect, oid: &str) {
        self.add(area, Target::CommitHash(oid.into()));
    }

    pub(super) fn row(&mut self, area: Rect, y: usize, height: usize, target: Target) {
        if y + height <= usize::from(area.height) {
            self.add(
                Rect::new(area.x, area.y + y as u16, area.width, height as u16),
                target,
            );
        }
    }
    pub(super) fn block(&mut self, area: Rect, target: Target) {
        self.regions.clear();
        self.targets.clear();
        self.add(area, target);
    }

    pub(super) fn terminal(&mut self, view: &View) {
        let terminals = view.terminals.borrow();
        if terminals.visible
            && let Some(id) = terminals.active
        {
            self.add(terminals.area, Target::Terminal(id));
        }
    }

    fn hit(&self, event: MouseEvent) -> Option<&Target> {
        self.targets
            .iter()
            .rev()
            .find(|(area, _)| area.contains((event.column, event.row).into()))
            .map(|(_, target)| target)
    }
}

#[derive(Default)]
pub struct DetailsSplit(Option<(u16, u16)>);

impl DetailsSplit {
    pub(super) fn size(&self, total: u16, default: u16) -> u16 {
        let Some((value, whole)) = self.0 else {
            return default;
        };
        Self::clamp(
            ((u32::from(value) * u32::from(total)) / u32::from(whole)) as u16,
            total,
        )
    }

    fn clamp(value: u16, total: u16) -> u16 {
        let left = 12.min(total / 2);
        let right = 38.min(total - left);
        value.clamp(left, total - right)
    }

    fn set(&mut self, area: Rect, event: MouseEvent) {
        let at = event.column.saturating_sub(area.x);
        self.0 = Some((Self::clamp(at, area.width), area.width.max(1)));
    }
}

#[derive(Default)]
pub(super) struct Router {
    hits: HitMap,
    split: Option<Rect>,
    thumb: Option<(Surface, Rect, u16)>,
    armed: Option<Target>,
    down: Option<Target>,
    // A completed click arms the second press on the same rendered item.
    click: Option<(Target, Instant)>,
    // Capture only a press that started a local selection or a child mouse gesture.
    pressed: Option<(u64, MouseButton, Rect)>,
}

impl Router {
    pub(super) fn clear_click(&mut self) {
        self.split = None;
        self.thumb = None;
        self.armed = None;
        self.down = None;
        self.click = None;
    }

    pub(super) fn invalidate(&mut self, view: &mut View) {
        self.clear_click();
        self.publish(HitMap::default(), view);
    }

    pub(super) fn publish(&mut self, hits: HitMap, view: &mut View) {
        if let Some((id, _, rect)) = self.pressed
            && !hits.targets.contains(&(rect, Target::Terminal(id)))
        {
            self.pressed = None;
            view.terminals.get_mut().cancel_mouse(id);
        }
        if self
            .down
            .as_ref()
            .or_else(|| self.click.as_ref().map(|(t, _)| t))
            .is_some_and(|t| !hits.targets.iter().any(|(_, target)| target == t))
        {
            self.clear_click();
        }
        if self
            .armed
            .as_ref()
            .is_some_and(|t| !hits.targets.iter().any(|(_, hit)| hit == t))
        {
            self.armed = None;
        }
        if let Some((s, track, _)) = self.thumb
            && !hits
                .regions
                .iter()
                .any(|(_, id, m)| *id == s && m.track == track)
        {
            self.thumb = None;
        }
        if let Some(area) = self.split
            && !hits
                .targets
                .iter()
                .any(|(_, t)| *t == Target::Divider(area))
        {
            self.split = None;
        }
        for (_, surface, _) in &self.hits.regions {
            if matches!(
                surface,
                Surface::Menu
                    | Surface::Search
                    | Surface::Worktrees
                    | Surface::ProjectTranscripts
                    | Surface::OpenSessions
                    | Surface::SessionHistory
                    | Surface::SessionRecovery
                    | Surface::Paths
                    | Surface::Source
            ) && !hits.regions.iter().any(|(_, id, _)| id == surface)
                && !matches!(surface, Surface::OpenSessions | Surface::SessionHistory if view.open_sessions.is_some())
                && !matches!(surface, Surface::SessionRecovery if view.session_recovery.is_some())
                && !matches!(surface, Surface::Search if view.editing)
                && !matches!(surface, Surface::Worktrees if view.worktree_picker.is_some())
                && !matches!(surface, Surface::ProjectTranscripts if view.transcript_dialogs.picker.is_some())
            {
                view.mouse_scroll.remove(*surface);
            }
        }
        self.hits = hits;
    }

    fn target(&self, event: MouseEvent) -> Option<Target> {
        match event.kind {
            Kind::Up(button) | Kind::Drag(button) => self
                .pressed
                .filter(|(_, pressed, _)| *pressed == button)
                .map(|(id, _, _)| Target::Terminal(id)),
            _ => self.hits.hit(event).cloned(),
        }
    }

    /// Return the same action the event loop would receive from keyboard input.
    pub(super) fn dispatch(
        &mut self,
        event: MouseEvent,
        browser: &mut Browser,
        view: &mut View,
    ) -> Option<Action> {
        if let Some(area) = self.split {
            match event.kind {
                Kind::Drag(MouseButton::Left) | Kind::Up(MouseButton::Left) => {
                    view.details_split.set(area, event);
                    if matches!(event.kind, Kind::Up(_)) {
                        self.split = None;
                    }
                    return Some(Action::Continue);
                }
                Kind::Down(_) => self.split = None,
                _ => return None,
            }
        }
        if let Some((surface, _, grab)) = self.thumb {
            match event.kind {
                Kind::Drag(MouseButton::Left) | Kind::Up(MouseButton::Left) => {
                    let (_, _, m) = self.hits.regions.iter().find(|(_, s, _)| *s == surface)?;
                    if matches!(event.kind, Kind::Up(_)) {
                        self.thumb = None;
                    }
                    return scroll(surface, m.drag(event.row, grab), m.max, view);
                }
                Kind::Down(_) => self.thumb = None,
                _ => return None,
            }
        }
        if self.pressed.is_none()
            && let Some(&(_, surface, m)) = self
                .hits
                .regions
                .iter()
                .rev()
                .find(|(rect, _, _)| rect.contains((event.column, event.row).into()))
        {
            let top = match event.kind {
                Kind::ScrollUp => Some(m.top.saturating_sub(3)),
                Kind::ScrollDown => Some((m.top + 3).min(m.max)),
                Kind::Down(MouseButton::Left)
                    if m.track.contains((event.column, event.row).into()) =>
                {
                    self.clear_click();
                    match surface {
                        Surface::Details | Surface::WorkingChanges => {
                            view.git_details_focused = true
                        }
                        Surface::Git => view.git_details_focused = false,
                        _ => {}
                    }
                    let thumb = m.thumb();
                    if thumb.contains(&event.row) {
                        self.thumb = Some((surface, m.track, event.row - thumb.start));
                        return Some(Action::Continue);
                    }
                    Some(if event.row < thumb.start {
                        m.top.saturating_sub(m.page)
                    } else {
                        (m.top + m.page).min(m.max)
                    })
                }
                _ => None,
            };
            if let Some(top) = top {
                self.clear_click();
                return scroll(surface, top, m.max, view);
            }
        }
        let hit = self.hits.hit(event);
        if event.kind == Kind::Down(MouseButton::Left)
            && view.drawer_open
            && view.context() == 0
            && !view.modal_open()
            && matches!(
                hit,
                Some(Target::Dialog(super::DialogOwner::Search, ..) | Target::Search(_))
            )
        {
            view.select_workspace_mode(browser, 1);
            // The content moves when the tree collapses. Avoid activating a different row on release.
            self.clear_click();
            return Some(Action::Continue);
        }
        if let Some(armed) = self.armed.take() {
            if hit == Some(&armed) {
                match event.kind {
                    Kind::Up(MouseButton::Left) => {
                        if let Target::CommitHash(oid) = &armed {
                            if view.git_details_visible
                                && !view.modal_open()
                                && let Some(info) = view.git_details.as_mut()
                                && info.displayed_oid() == oid
                            {
                                view.git_details_focused = true;
                                info.copy_hash();
                            }
                            return Some(Action::Continue);
                        }
                        if let Target::Search(key) = armed {
                            if view.dialog_owner() == Some(super::DialogOwner::Search)
                                && super::search_rows(browser, view)
                                    .iter()
                                    .any(|session| session.key == key)
                            {
                                view.search_selected = Some(key.clone());
                                return Some(super::open_conversation(browser, view, key));
                            }
                            return Some(Action::Continue);
                        }
                        return dialog_control(&armed, browser, view);
                    }
                    Kind::Moved | Kind::Drag(MouseButton::Left) => {
                        self.armed = Some(armed);
                        return None;
                    }
                    _ => {}
                }
            }
        }
        if event.kind == Kind::Down(MouseButton::Left)
            && let Some(t @ (Target::Dialog(..) | Target::CommitHash(_) | Target::Search(_))) = hit
        {
            self.down = None;
            self.click = None;
            if matches!(
                t,
                Target::Dialog(_, crate::modal::Control::Button(..), _)
                    | Target::CommitHash(_)
                    | Target::Search(_)
            ) {
                self.armed = Some(t.clone());
                return Some(Action::Continue);
            }
            return dialog_control(t, browser, view);
        }
        if event.kind == Kind::Up(MouseButton::Left) {
            if let Some(first) = self.down.take()
                && hit == Some(&first)
            {
                self.click = Some((first, Instant::now()));
            }
        } else if !matches!(event.kind, Kind::Moved | Kind::Down(MouseButton::Left)) {
            self.clear_click();
        }
        let previous = if matches!(event.kind, Kind::Down(_)) {
            self.down = None;
            self.click.take()
        } else {
            None
        };
        if matches!(event.kind, Kind::Down(_))
            && let Some((id, _, _)) = self.pressed.take()
        {
            view.terminals.get_mut().cancel_mouse(id);
        }
        let target = self.target(event);
        if matches!(event.kind, Kind::Up(_)) && target.is_some() {
            self.pressed = None;
        }
        match target {
            Some(Target::Divider(area)) if event.kind == Kind::Down(MouseButton::Left) => {
                self.clear_click();
                self.split = Some(area);
                Some(Action::Continue)
            }
            Some(Target::WorkspaceTab(tab)) if event.kind == Kind::Down(MouseButton::Left) => {
                view.select_workspace_mode(browser, tab);
                if tab == 0
                    && let Some(focus) = view.actions_focus_mut()
                {
                    *focus = false;
                }
                Some(Action::Continue)
            }
            Some(Target::Drawer) if event.kind == Kind::Down(MouseButton::Left) => {
                Some(execute_command(Command::ToggleDrawer, browser, view))
            }
            Some(Target::PreviewCommand(edit)) if event.kind == Kind::Down(MouseButton::Left) => {
                Some(super::preview_shortcut(browser, view, edit))
            }
            Some(Target::GitDetails) if event.kind == Kind::Down(MouseButton::Left) => {
                view.git_details_focused = true;
                Some(Action::Continue)
            }
            Some(Target::GitCommand(command)) if event.kind == Kind::Down(MouseButton::Left) => {
                Some(execute_command(command, browser, view))
            }
            Some(Target::WorkingChange(root, file))
                if event.kind == Kind::Down(MouseButton::Left) =>
            {
                if view.git_details_visible
                    && !view.modal_open()
                    && super::selected_working_changes(browser, view).as_ref() == Some(&root)
                    && let Some(pane) = view.working_changes.as_mut()
                    && pane.root() == root
                    && pane.click(file, true)
                {
                    view.git_details_focused = true;
                }
                Some(Action::Continue)
            }
            Some(Target::Tab(i)) if event.kind == Kind::Down(MouseButton::Left) => {
                if let Some(info) = view.commit_info.as_mut() {
                    info.select_tab(i);
                } else {
                    view.git_details.as_mut()?.select_tab(i);
                    view.git_details_focused = true;
                    view.git_details_tab = i;
                }
                Some(Action::Continue)
            }
            Some(target)
                if matches!(
                    event.kind,
                    Kind::Down(MouseButton::Left | MouseButton::Right)
                ) && target.is_browse_target() =>
            {
                let context = matches!(event.kind, Kind::Down(MouseButton::Right));
                if context && !target.has_context_menu() {
                    return None;
                }
                if !select_target(&target, browser, view) {
                    return Some(Action::Continue);
                }
                if context {
                    super::open_help(browser, view);
                } else if matches!(target, Target::Menu(_))
                    || previous.is_some_and(|(t, at)| {
                        t == target && at.elapsed() <= Duration::from_millis(400)
                    })
                {
                    if matches!(target, Target::Project(_)) {
                        super::project_filter::activate(browser, view);
                        return Some(Action::Continue);
                    }
                    return Some(super::handle_mapped_key(
                        browser,
                        view,
                        crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Enter),
                    ));
                } else if !matches!(
                    target,
                    Target::Disclosure(_) | Target::GitPane | Target::FolderPane
                ) {
                    self.down = Some(target);
                }
                Some(Action::Continue)
            }
            Some(Target::Subagents(target)) if event.kind == Kind::Down(MouseButton::Left) => {
                if select_target(&target, browser, view) {
                    return Some(execute_command(Command::ToggleSubagents, browser, view));
                }
                Some(Action::Continue)
            }
            Some(Target::Actions) if event.kind == Kind::Down(MouseButton::Left) => {
                if view.drawer_open
                    && let Some(focus) = view.actions_focus_mut()
                {
                    *focus = true;
                }
                super::open_help(browser, view);
                Some(Action::Continue)
            }
            Some(Target::Bindings) if event.kind != Kind::Moved => {
                if let Some(editor) = &mut view.binding_editor
                    && editor.input(&mut view.bindings, Event::Mouse(event))
                {
                    view.binding_editor = None;
                }
                Some(Action::Continue)
            }
            Some(Target::Preview(key))
                if event.kind == Kind::Down(MouseButton::Left)
                    && super::preview_session(browser, view)
                        .is_some_and(|session| session.key == key) =>
            {
                Some(execute_command(Command::GitSelectWorktree, browser, view))
            }
            Some(Target::Terminal(id)) if view.terminals.get_mut().active == Some(id) => {
                let terminals = view.terminals.get_mut();
                let result = terminals.mouse(event);
                if let Err(error) = result {
                    view.message = Some(error.to_string());
                    return Some(Action::Continue);
                }
                if let Kind::Down(button) = event.kind
                    && terminals.mouse_pressed(id)
                {
                    self.pressed = Some((id, button, terminals.area));
                }
                (event.kind != Kind::Moved).then_some(Action::Continue)
            }
            _ => None,
        }
    }
}

fn scroll(surface: Surface, top: usize, max: usize, view: &mut View) -> Option<Action> {
    use super::DialogOwner::*;
    let value = top.min(u16::MAX as usize) as u16;
    match surface {
        Surface::Dialog(owner) if view.dialog_owner() == Some(owner) => match owner {
            Preview | Review => view.checkout_preview.scroll_to(value, false),
            TerminalRecovery => view.terminal_recovery.as_mut()?.scroll = value,
            Error => view.error_dialog.as_mut()?.scroll = value,
            SessionRelease => view.session_release.as_mut()?.mouse_scroll(value),
            Discard => view.discard.as_mut()?.scroll = value,
            FolderMove => view.folder_move.as_mut()?.scroll = value,
            Relink => view.relink_scroll = value,
            SessionInfo => view.info.as_mut()?.dialog.scroll = value,
            CommitInfo => view.commit_info.as_mut()?.dialog.scroll = value,
            WorkingChanges => view.working_changes_dialog.as_mut()?.pane.scroll_to(top),
            _ => return None,
        },
        Surface::PreviewOutput if view.dialog_owner() == Some(Review) => {
            view.checkout_preview.scroll_to(value, true)
        }
        Surface::Dialog(_) | Surface::PreviewOutput => return None,
        Surface::Bindings => view.binding_editor.as_mut()?.mouse_top = Some(top),
        Surface::Details => view.git_details.as_mut()?.dialog.scroll = value,
        Surface::WorkingChanges => view.working_changes.as_mut()?.scroll_to(top),
        s => {
            if s == Surface::Git {
                view.history.scroll_to_boundary(top == max);
            }
            view.mouse_scroll.set(s, top);
        }
    }
    Some(Action::Continue)
}
fn dialog_control(target: &Target, browser: &mut Browser, view: &mut View) -> Option<Action> {
    use super::DialogOwner::*;
    use crate::modal::Control::*;
    let Target::Dialog(owner, control, _) = target else {
        return None;
    };
    if view.dialog_owner() != Some(*owner) {
        return None;
    }
    let i = match control {
        WorkingChange(path) => {
            view.working_changes_dialog.as_mut()?.click(path.clone());
            return Some(Action::Continue);
        }
        Button(i, _) | Field(i, _) => *i,
        DeepSearch | PathView(_) => 0,
        Scroll(_) | Bounds => return None,
    };
    let caret = match control {
        Field(_, offset) => *offset,
        _ => 0,
    };
    let button = matches!(control, Button(..));
    let mut key = crossterm::event::KeyCode::Enter;
    match owner {
        SessionJumpFailure => view.session_jump_failure.as_mut()?.focus = i,
        OpenSessions | Worktrees => {
            key = match control {
                Button(_, "Close") => crossterm::event::KeyCode::Esc,
                Button(_, "Info") => crossterm::event::KeyCode::Char('i'),
                Button(_, "Stop") => crossterm::event::KeyCode::Delete,
                Button(_, "Open") => crossterm::event::KeyCode::Enter,
                Button(_, "Actions") => crossterm::event::KeyCode::Char('?'),
                _ => return None,
            };
        }
        Preview => {
            if view.checkout_preview.focus_mouse_control(control) && button {
                view.checkout_preview.input(Event::Key(key.into()));
            }
            return Some(Action::Continue);
        }
        Review => {
            if button {
                view.checkout_preview.review_input(Event::Key(key.into()));
            }
            return Some(Action::Continue);
        }
        Help => view.help_control = if button { i + 1 } else { 0 },
        Search => {
            if view.drawer_open && view.context() == 1 && button {
                view.search_control = match control {
                    Button(_, "New session") => 6,
                    Button(_, "New worktree") => 7,
                    _ => return None,
                };
            } else if matches!(control, DeepSearch) {
                browser.deep_search = !browser.deep_search;
                view.search_selected = None;
                view.search_control = if view.workspace_search_visible() {
                    0
                } else {
                    3
                };
            } else {
                view.search_control = if button { i + 1 } else { 0 };
            }
        }
        Harness => view.source_control = i + 1,
        TerminalRecovery => view.terminal_recovery.as_mut()?.choice = i,
        Error => view.error_dialog.as_mut()?.button_focus = i,
        SessionInfo => view.info.as_mut()?.dialog.button_focus = i,
        CommitInfo => view.commit_info.as_mut()?.dialog.button_focus = i,
        WorkingChanges => {
            let changes = view.working_changes_dialog.as_mut()?;
            changes.tree_focused = false;
            changes.dialog.button_focus = i;
        }
        SessionRelease => view.session_release.as_mut()?.focus_button(i),
        Discard => {
            let m = view.discard.as_mut()?;
            m.focus = if button { i + 1 } else { 0 };
            if !button {
                m.caret = caret;
            }
        }
        WorktreeCreate => {
            let m = view.worktree_create.as_mut()?;
            m.focus = if button { i + 2 } else { i };
            if !button {
                m.caret[i] = caret;
            }
        }
        ChooseFolder | FolderMove | Relink => {
            if matches!(control, Button(_, "Continue recovery")) {
                key = crossterm::event::KeyCode::Char('u');
            } else if matches!(control, Button(0, "Cancel" | "Close" | "Back")) {
                key = crossterm::event::KeyCode::Esc;
            }
            let picker = if *owner == ChooseFolder {
                Some(&mut view.creation_destination.as_mut()?.picker)
            } else if *owner == FolderMove {
                let m = view.folder_move.as_mut()?;
                if m.plan.is_some() {
                    m.action_back = i == 0;
                    None
                } else {
                    m.picker.as_mut()
                }
            } else {
                let m = view.relink.as_mut()?;
                if m.reviewing() {
                    view.relink_back = i == 0;
                    None
                } else {
                    m.picker.as_mut()
                }
            };
            if let Some(p) = picker {
                if let PathView(worktrees) = control {
                    p.focus = 1;
                    view.mouse_scroll.remove(Surface::Paths);
                    let direction = if *worktrees {
                        crossterm::event::KeyCode::Right
                    } else {
                        crossterm::event::KeyCode::Left
                    };
                    return Some(super::handle_mapped_key(browser, view, direction.into()));
                }
                p.focus = if !button {
                    0
                } else if i == 0 {
                    3
                } else {
                    2
                };
                if !button {
                    p.focus_path();
                    p.caret = caret;
                }
            }
        }
    }
    Some(if button {
        super::handle_mapped_key(browser, view, key.into())
    } else {
        Action::Continue
    })
}

impl Target {
    fn has_context_menu(&self) -> bool {
        matches!(
            self,
            Self::Folder(_)
                | Self::Child(..)
                | Self::Session(_)
                | Self::TerminalRow(_)
                | Self::OpenSession(_)
                | Self::HistorySession(_)
                | Self::Git(..)
        )
    }
    fn is_browse_target(&self) -> bool {
        self.has_context_menu()
            || matches!(
                self,
                Self::CreateSession(_)
                    | Self::Project(_)
                    | Self::FolderTerminals(_)
                    | Self::Disclosure(_)
                    | Self::GitPane
                    | Self::FolderPane
                    | Self::Menu(_)
                    | Self::Worktree(_)
                    | Self::ProjectTranscript(_)
                    | Self::OpenSession(_)
                    | Self::HistorySession(_)
                    | Self::RecoverySession(_)
                    | Self::Source(_)
                    | Self::Path(..)
            )
    }
}

fn select_target(target: &Target, browser: &mut Browser, view: &mut View) -> bool {
    let drawer = match target {
        Target::Session(_) | Target::TerminalRow(_) | Target::CreateSession(_) => Some(false),
        Target::Project(_)
        | Target::Folder(_)
        | Target::FolderTerminals(_)
        | Target::Child(..)
        | Target::Disclosure(_)
        | Target::Git(..)
        | Target::GitPane
        | Target::FolderPane => Some(true),
        _ => None,
    };
    // A Git annotation can show a Sessions list for a different checkout.
    // Resolve that list before changing focus, which closes the preview.
    let preview_folder = if let Target::Session(key) = target {
        super::preview_session(browser, view).and_then(|preview| {
            let row = browser.all().into_iter().find(|s| {
                &s.key == key
                    && s.cwd == preview.cwd
                    && (!s.archived || browser.include_archived || s.key == preview.key)
            })?;
            Some(
                row.cwd
                    .map(FolderFilter::Path)
                    .unwrap_or(FolderFilter::Unknown),
            )
        })
    } else {
        None
    };
    if let Some(drawer) = drawer {
        if view.modal_open() {
            return false;
        }
        if drawer {
            view.select_workspace_mode(
                browser,
                if matches!(target, Target::Git(..) | Target::GitPane) {
                    2
                } else {
                    0
                },
            );
        } else if view.drawer_open && !view.workspace_sessions {
            view.select_workspace_mode(browser, 1);
        }
        if let Some(focus) = view.actions_focus_mut() {
            *focus = false;
        }
        view.git_details_focused = false;
        view.normalize_focus();
    }
    if let Some(folder) = preview_folder {
        browser.query.clear();
        browser.select_folder(folder);
    }
    match target {
        Target::CreateSession(folder)
            if browser.folder == *folder && super::can_create(browser) =>
        {
            view.selected_session_terminal = None;
            view.session_create_folder = Some(folder.clone());
        }
        Target::Session(key)
            if if view.drawer_open && view.workspace_sessions {
                super::search_rows(browser, view)
                    .iter()
                    .any(|s| s.key == *key)
            } else {
                browser.visible().iter().any(|s| s.key == *key)
            } =>
        {
            if view.drawer_open && view.workspace_sessions {
                view.search_control = 4;
                view.search_selected = Some(key.clone());
            }
            view.session_create_folder = None;
            browser.selected = Some(key.clone());
            view.selected_session_terminal = None;
        }
        Target::TerminalRow(id)
            if if view.workspace_search_visible() {
                super::workspace_terminals(browser, view, &super::search_rows(browser, view))
            } else {
                super::session_terminal_rows(browser, view, &browser.visible())
            }
            .iter()
            .any(|t| t.id == *id) =>
        {
            if view.workspace_search_visible() {
                view.search_control = 4;
                view.search_selected = None;
            }
            view.session_create_folder = None;
            view.selected_session_terminal = Some(*id)
        }
        Target::Project(path) => {
            if !view.project_filter.active()
                || !browser
                    .project_results(&view.project_filter.query)
                    .iter()
                    .any(|row| &row.root == path)
            {
                return false;
            }
            view.project_filter.selected = Some(path.clone());
        }
        Target::Folder(_)
        | Target::FolderTerminals(_)
        | Target::Child(..)
        | Target::Disclosure(_) => {
            if view.project_filter.active()
                || (view.chooser_open()
                    && matches!(target, Target::FolderTerminals(_) | Target::Child(..)))
            {
                return false;
            }
            view.folder_rows_snapshot = None;
            let wanted = match target {
                Target::Disclosure(f) => Target::Folder(f.clone()),
                other => other.clone(),
            };
            let rows = view.folder_rows(browser);
            let Some(row) = rows.iter().find(|r| folder_target(r) == wanted) else {
                return false;
            };
            view.mouse_folder_top = Some(view.folder_top.get());
            view.select_folder_row(browser, row);
            if let Target::Disclosure(FolderFilter::Path(p)) = target {
                if !browser.expanded.remove(p) {
                    browser.expanded.insert(p.clone());
                }
            }
        }
        Target::Git(repo, key, offset)
            if view.history.repository().as_ref() == Some(repo)
                && !super::git_preview_blocked(browser, view) =>
        {
            let presentation = view.git_sessions.get_mut();
            presentation.sync_with_retained(browser, &view.history, view.stop_rows.sessions());
            return presentation.select_mouse_key(key, *offset, &mut view.history);
        }
        Target::GitPane | Target::FolderPane => {}
        Target::HistorySession(key) if view.terminals.borrow().session_history().contains(key) => {
            let Some(p) = view.open_sessions.as_mut() else {
                return false;
            };
            p.history.focused = true;
            p.history.selected = Some(key.clone());
        }
        Target::OpenSession(key)
            if super::activity::rows(browser, &view.stop_rows)
                .iter()
                .any(|row| row.session.key == *key) =>
        {
            let Some(p) = view.open_sessions.as_mut() else {
                return false;
            };
            p.history.focused = false;
            p.selected = Some(key.clone());
        }
        Target::RecoverySession(key) => {
            let Some(picker) = view.session_recovery.as_mut() else {
                return false;
            };
            return picker.select(browser, key);
        }
        Target::Worktree(path) => {
            let Some(p) = view.worktree_picker.as_mut() else {
                return false;
            };
            let Some(i) = p.matches.iter().position(|w| w.path == *path) else {
                return false;
            };
            p.selected = i;
        }
        Target::ProjectTranscript(path) => {
            let Some(picker) = view.transcript_dialogs.picker.as_mut() else {
                return false;
            };
            let Some(index) = picker.rows.iter().position(|row| row.path == *path) else {
                return false;
            };
            picker.selected = index;
        }
        Target::Source(id) if view.source_picker.is_some() => {
            let Some(i) = super::creation_sources(browser)
                .iter()
                .position(|s| s == id)
            else {
                return false;
            };
            view.source_picker = Some(i);
            view.source_control = 0;
        }
        Target::Menu(command) if view.help => {
            let Some(i) = super::filtered_menu_entries(browser, view)
                .iter()
                .position(|e| e.command == *command)
            else {
                return false;
            };
            view.help_selected = i;
            view.help_control = 0;
        }
        Target::Path(path, worktrees) => {
            let fields = if let Some(destination) = &mut view.creation_destination {
                Some((&mut destination.picker, &mut destination.input))
            } else if let Some(m) = &mut view.folder_move {
                m.picker.as_mut().map(|picker| (picker, &mut m.input))
            } else if let Some(m) = &mut view.relink {
                m.error = None;
                m.picker.as_mut().map(|picker| (picker, &mut m.input))
            } else {
                None
            };
            return fields
                .is_some_and(|(picker, input)| picker.click_path(input, path, *worktrees));
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{
        cleanup_tests::{entry_fixture, launch_folder_terminal},
        draw_frame,
    };
    use ratatui::{Terminal, backend::TestBackend};
    use std::path::Path;

    fn event(kind: Kind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }
    }

    fn render(display: &mut Terminal<TestBackend>, browser: &Browser, view: &View) -> HitMap {
        let mut hits = HitMap::default();
        display
            .draw(|frame| draw_frame(frame, browser, view, &mut hits))
            .unwrap();
        hits
    }

    #[test]
    fn project_click_highlights_and_double_click_selects_the_root() {
        let mut browser = entry_fixture(1, 1);
        browser.open_folder("/elsewhere".into());
        let original = browser.folder.clone();
        let mut view = View::default();
        view.show_workspace_tab(0);
        super::super::handle_key(
            &mut browser,
            &mut view,
            crossterm::event::KeyCode::Char('t').into(),
        );
        let mut display = Terminal::new(TestBackend::new(80, 28)).unwrap();
        let mut router = Router::default();
        router.publish(render(&mut display, &browser, &view), &mut view);
        let rect = router
            .hits
            .targets
            .iter()
            .find(|(_, target)| *target == Target::Project("/tmp".into()))
            .unwrap()
            .0;
        let down = event(Kind::Down(MouseButton::Left), rect.x + 1, rect.y);
        router.dispatch(down, &mut browser, &mut view);
        assert_eq!(
            view.project_filter.selected.as_deref(),
            Some(Path::new("/tmp"))
        );
        assert_eq!(browser.folder, original);
        router.dispatch(
            event(Kind::Up(MouseButton::Left), down.column, down.row),
            &mut browser,
            &mut view,
        );
        assert_eq!(
            router.dispatch(down, &mut browser, &mut view),
            Some(Action::Continue)
        );
        assert_eq!(browser.folder, FolderFilter::Path("/tmp".into()));
        assert_eq!(view.context(), 0);
        assert!(!view.project_filter.active());
        assert!(view.resume_selection.is_none());
    }

    #[test]
    fn directory_selector_and_content_tabs_have_independent_click_targets() {
        let mut browser = entry_fixture(2, 1);
        super::super::select_git_fixture(&mut browser, "/synthetic/repo");
        for width in [30, 60, 180] {
            let mut view = View::default();
            super::super::seed_workspace(&browser, &mut view);
            view.show_workspace_tab(2);
            let mut display = Terminal::new(TestBackend::new(width, 32)).unwrap();
            let mut router = Router::default();
            let collapsed = render(&mut display, &browser, &view);
            let target = |hits: &HitMap, tab| {
                hits.targets
                    .iter()
                    .find(|(_, target)| *target == Target::WorkspaceTab(tab))
                    .unwrap()
                    .0
            };
            let selector = target(&collapsed, 0);
            let search = target(&collapsed, 1);
            let git = target(&collapsed, 2);
            assert_eq!((search.x, search.y), (selector.right() + 1, selector.y));
            let shell = super::super::workspace_shell_rect(display.backend().buffer().area);
            assert_eq!((selector.x, selector.y), (shell.x + 2, shell.y));
            assert!(git.right() < shell.right() && search.right() < git.x);
            let before = display.backend().buffer().clone();
            view.workspace_keyboard.alt_down = 1;
            let hinted = render(&mut display, &browser, &view);
            for (index, field) in [selector, search, git].into_iter().enumerate() {
                assert_eq!(target(&hinted, index), field);
                assert_eq!(
                    hinted.hit(event(Kind::Moved, field.right() - 1, field.y)),
                    Some(&Target::WorkspaceTab(index))
                );
                let cells = display.backend().buffer();
                let text: String = (field.x..field.right())
                    .map(|x| cells[(x, field.y)].symbol())
                    .collect();
                assert!(text.contains(&format!("{} · ", index + 1)));
                assert_eq!(
                    cells[(field.x, field.y)].bg == ratatui::style::Color::Cyan,
                    index == 2
                );
            }
            for y in shell.y + 1..shell.bottom() {
                for x in shell.x..shell.right() {
                    assert_eq!(before[(x, y)], display.backend().buffer()[(x, y)]);
                }
            }
            view.workspace_keyboard.alt_down = 0;
            router.publish(collapsed, &mut view);
            router.dispatch(
                event(Kind::Down(MouseButton::Left), selector.x, selector.y),
                &mut browser,
                &mut view,
            );
            assert_eq!((view.context(), view.content_tab()), (0, 2));
            let expanded = render(&mut display, &browser, &view);
            let search = target(&expanded, 1);
            assert_eq!(search.y, selector.y);
            router.publish(expanded, &mut view);
            router.dispatch(
                event(Kind::Down(MouseButton::Left), search.x, search.y),
                &mut browser,
                &mut view,
            );
            assert_eq!((view.context(), view.content_tab()), (1, 1));
        }
    }

    #[test]
    fn wheel_track_and_thumb_share_the_drawn_list_without_selecting_another_row() {
        let mut browser = entry_fixture(100, 1);
        let mut view = View::default();
        view.show_workspace_tab(1);
        let selected = browser.selected.clone();
        let original_focus = view.context();
        let mut display = Terminal::new(TestBackend::new(90, 46)).unwrap();
        let mut router = Router::default();
        router.publish(render(&mut display, &browser, &view), &mut view);
        let metrics = |router: &Router| {
            router
                .hits
                .regions
                .iter()
                .find(|(_, s, _)| *s == Surface::Sessions)
                .unwrap()
                .2
        };
        let m = metrics(&router);
        let left = MouseButton::Left;
        router.dispatch(
            event(Kind::ScrollDown, m.track.x - 1, m.track.y),
            &mut browser,
            &mut view,
        );
        router.publish(render(&mut display, &browser, &view), &mut view);
        let m = metrics(&router);
        assert_eq!(m.top, 3);
        router.dispatch(
            event(Kind::Down(left), m.track.x, m.track.bottom() - 1),
            &mut browser,
            &mut view,
        );
        router.publish(render(&mut display, &browser, &view), &mut view);
        let page = metrics(&router);
        assert_eq!(page.top, (3 + m.page).min(m.max));
        let grab = page.thumb().end - 1;
        assert!(grab > page.thumb().start);
        router.dispatch(
            event(Kind::Down(left), m.track.x, grab),
            &mut browser,
            &mut view,
        );
        router.dispatch(event(Kind::Drag(left), 0, grab), &mut browser, &mut view);
        assert_eq!(view.mouse_scroll.get(Surface::Sessions), Some(page.top));
        router.dispatch(
            event(Kind::Drag(left), 0, u16::MAX),
            &mut browser,
            &mut view,
        );
        router.publish(render(&mut display, &browser, &view), &mut view);
        assert_eq!(metrics(&router).top, page.max);
        router.dispatch(event(Kind::Up(left), 0, 0), &mut browser, &mut view);
        assert_eq!(view.mouse_scroll.get(Surface::Sessions), Some(0));
        assert!(router.thumb.is_none());
        router.publish(render(&mut display, &browser, &view), &mut view);
        router.dispatch(
            event(Kind::Down(left), m.track.x, m.track.y),
            &mut browser,
            &mut view,
        );
        router.invalidate(&mut view);
        assert!(
            router
                .dispatch(
                    event(Kind::Drag(left), m.track.x, grab),
                    &mut browser,
                    &mut view
                )
                .is_none()
        );
        assert_eq!(
            (browser.selected, view.context()),
            (selected, original_focus)
        );
    }

    #[test]
    fn partially_visible_rows_own_only_their_rendered_lines() {
        use ratatui::{text::Line, widgets::ListItem};
        let mut hits = HitMap::default();
        hits.offsets.set(Surface::Search, 1);
        let rows = vec![
            ListItem::new(vec![Line::from("head"), Line::from("tail")]),
            ListItem::new(vec![
                Line::from("next"),
                Line::from("more"),
                Line::from("last"),
            ]),
        ];
        let mut display = Terminal::new(TestBackend::new(9, 3)).unwrap();
        let frame = display
            .draw(|f| {
                assert!(hits.manual_list(
                    f,
                    ListViewport::new(
                        Rect::new(0, 0, 8, 3),
                        Rect::new(8, 0, 1, 3),
                        Surface::Search
                    ),
                    &rows,
                    None,
                    Default::default(),
                    |i| Some(Target::Source(i))
                ));
            })
            .unwrap();
        for (y, (symbol, index)) in [("t", 0), ("n", 1), ("m", 1)].into_iter().enumerate() {
            assert_eq!(frame.buffer[(0, y as u16)].symbol(), symbol);
            assert_eq!(
                hits.hit(event(Kind::Moved, 0, y as u16)),
                Some(&Target::Source(index))
            );
        }
    }

    #[tokio::test]
    async fn dividers_clamp_and_remember_their_proportions_across_hidden_layouts() {
        let (mut browser, history) = crate::git_sessions::tests::fixture().await;
        crate::tui::select_git_fixture(&mut browser, "/repo/.git");
        let mut view = View {
            history,
            ..Default::default()
        };
        super::super::seed_workspace(&browser, &mut view);
        view.toggle_drawer();
        let mut router = Router::default();
        let mut wide = Terminal::new(TestBackend::new(160, 40)).unwrap();
        let mut compact = Terminal::new(TestBackend::new(85, 25)).unwrap();
        let left = MouseButton::Left;
        view.drawer_git = true;
        view.git_details_visible = true;
        view.normalize_focus();
        router.publish(render(&mut wide, &browser, &view), &mut view);
        let (edge, owner) = router
            .hits
            .targets
            .iter()
            .find_map(|(r, t)| match t {
                Target::Divider(owner) => Some((*r, *owner)),
                _ => None,
            })
            .unwrap();
        for (column, details) in [(edge.x + 2, true), (owner.x + 2, false)] {
            router.dispatch(
                event(Kind::Down(left), column, owner.y),
                &mut browser,
                &mut view,
            );
            assert_eq!(view.git_details_focused, details);
        }
        let press = event(
            Kind::Down(left),
            edge.x + edge.width / 2,
            edge.y + edge.height / 2,
        );
        assert_eq!(router.hits.hit(press), Some(&Target::Divider(owner)));
        router.dispatch(press, &mut browser, &mut view);
        router.dispatch(event(Kind::Drag(left), 0, 0), &mut browser, &mut view);
        let (total, min, other) = (owner.width, 12, 38);
        assert_eq!(view.details_split.size(total, 0), min);
        router.publish(render(&mut wide, &browser, &view), &mut view);
        router.dispatch(
            event(Kind::Up(left), u16::MAX, u16::MAX),
            &mut browser,
            &mut view,
        );
        assert_eq!(view.details_split.size(total, 0), total - other);
        assert!(router.split.is_none());
        router.publish(render(&mut wide, &browser, &view), &mut view);
        let edge = router
            .hits
            .targets
            .iter()
            .find(|(_, t)| *t == Target::Divider(owner))
            .unwrap()
            .0;
        router.dispatch(
            event(
                Kind::Down(left),
                edge.x + edge.width / 2,
                edge.y + edge.height / 2,
            ),
            &mut browser,
            &mut view,
        );
        router.publish(render(&mut compact, &browser, &view), &mut view);
        assert!(router.split.is_none());
        assert_eq!(view.details_split.size(total, 0), total - other);
    }

    #[test]
    fn empty_activity_panel_actions_button_offers_close() {
        let mut browser = Browser::new(vec![]);
        let mut view = View {
            open_sessions: Some(Default::default()),
            ..Default::default()
        };
        let mut router = Router::default();
        let mut display = Terminal::new(TestBackend::new(100, 25)).unwrap();
        router.publish(render(&mut display, &browser, &view), &mut view);
        let button = router
            .hits
            .targets
            .iter()
            .find(|(_, target)| {
                matches!(
                    target,
                    Target::Dialog(_, crate::modal::Control::Button(_, "Actions"), _)
                )
            })
            .unwrap()
            .0;
        for kind in [Kind::Down(MouseButton::Left), Kind::Up(MouseButton::Left)] {
            router.dispatch(event(kind, button.x, button.y), &mut browser, &mut view);
        }
        assert!(view.help);
        let entries = view.help_entries.as_ref().unwrap();
        assert_eq!(entries[view.help_selected].label, "Close Activity panel");
        crate::tui::handle_key(
            &mut browser,
            &mut view,
            crossterm::event::KeyCode::Enter.into(),
        );
        assert!(!view.help && view.open_sessions.is_none());

        view.open_sessions = Some(Default::default());
        view.bindings = crate::tui::bindings::Bindings::from_config(
            "config.toml".into(),
            r#"[keybindings]
"actions.open" = ["F10"]
"open.close" = ["F11"]"#,
        )
        .unwrap();
        let mut compact = Terminal::new(TestBackend::new(38, 12)).unwrap();
        render(&mut compact, &browser, &view);
        let text: String = compact
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("F10 → Actions"));
        crate::tui::handle_key(
            &mut browser,
            &mut view,
            crossterm::event::KeyCode::F(10).into(),
        );
        assert!(view.help);
        assert!(
            view.help_entries.as_ref().unwrap()[view.help_selected]
                .shortcut
                .contains("F11")
        );
    }

    #[test]
    fn a_button_requires_release_in_the_same_foreground_dialog() {
        let mut browser = entry_fixture(1, 1);
        let mut view = View {
            help: true,
            ..Default::default()
        };
        let mut router = Router::default();
        let mut display = Terminal::new(TestBackend::new(100, 25)).unwrap();
        router.publish(render(&mut display, &browser, &view), &mut view);
        let close = router
            .hits
            .targets
            .iter()
            .find(|(_, t)| {
                matches!(
                    t,
                    Target::Dialog(_, crate::modal::Control::Button(_, "Close"), _)
                )
            })
            .unwrap()
            .0;
        let left = MouseButton::Left;
        let press = event(Kind::Down(left), close.x, close.y);
        let release = event(Kind::Up(left), close.x, close.y);
        router.dispatch(press, &mut browser, &mut view);
        router.dispatch(event(Kind::Drag(left), 0, 0), &mut browser, &mut view);
        router.dispatch(release, &mut browser, &mut view);
        assert!(view.help);
        router.dispatch(press, &mut browser, &mut view);
        view.error_dialog = Some(crate::error_dialog::ErrorDialog::new(
            "Error", "Summary", "Details",
        ));
        router.publish(render(&mut display, &browser, &view), &mut view);
        router.dispatch(release, &mut browser, &mut view);
        assert!(view.help && view.error_dialog.is_some());
        let close = router
            .hits
            .targets
            .iter()
            .find(|(_, t)| {
                matches!(
                    t,
                    Target::Dialog(_, crate::modal::Control::Button(_, "Close"), _)
                )
            })
            .unwrap()
            .0;
        for kind in [Kind::Down(left), Kind::Up(left)] {
            router.dispatch(event(kind, close.x, close.y), &mut browser, &mut view);
        }
        assert!(view.help && view.error_dialog.is_none());
    }

    #[test]
    fn stopping_a_session_requires_confirming_the_session_still_on_screen() {
        use crate::tui::handle_mapped_key;
        use crossterm::event::KeyCode;
        let mut browser = entry_fixture(2, 1);
        let mut view = View::default();
        let mut display = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut router = Router::default();
        let review = |index: usize| {
            let target =
                super::super::codex_target(&browser, browser.visible()[index].clone()).unwrap();
            crate::session_release_ui::Modal::new("state".into(), vec![target], false)
        };
        view.session_release = Some(review(0usize));
        let next = review(1);
        router.publish(render(&mut display, &browser, &view), &mut view);
        let stop = router
            .hits
            .targets
            .iter()
            .find(|(_, t)| {
                matches!(
                    t,
                    Target::Dialog(_, crate::modal::Control::Button(_, "Stop"), _)
                )
            })
            .unwrap()
            .0;
        let press = event(Kind::Down(MouseButton::Left), stop.x, stop.y);
        let release = event(Kind::Up(MouseButton::Left), stop.x, stop.y);
        assert!(
            router
                .dispatch(
                    event(Kind::Down(MouseButton::Left), 0, 0),
                    &mut browser,
                    &mut view
                )
                .is_none()
        );
        assert!(view.session_release.is_some());
        router.dispatch(press, &mut browser, &mut view);
        view.session_release = Some(next);
        router.publish(render(&mut display, &browser, &view), &mut view);
        assert!(router.dispatch(release, &mut browser, &mut view).is_none());
        assert_eq!(
            handle_mapped_key(&mut browser, &mut view, KeyCode::Enter.into()),
            Action::CloseSessionRelease
        );
        handle_mapped_key(&mut browser, &mut view, KeyCode::Tab.into());
        assert_eq!(
            handle_mapped_key(&mut browser, &mut view, KeyCode::Enter.into()),
            Action::ApplySessionRelease
        );
        router.publish(render(&mut display, &browser, &view), &mut view);
        router.dispatch(press, &mut browser, &mut view);
        assert_eq!(
            router.dispatch(release, &mut browser, &mut view),
            Some(Action::ApplySessionRelease)
        );
    }

    #[tokio::test]
    async fn git_rows_keep_mouse_input_in_workspace() {
        use crate::git_sessions::tests::{add_session, fixture};
        let (mut browser, history) = fixture().await;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().to_str().unwrap();
        let key = add_session(
            &mut browser,
            "Selected preview",
            path,
            "/worktree",
            "/repo/.git",
            crate::domain::RuntimeStatus::Running,
            1,
        );
        crate::tui::select_git_fixture(&mut browser, "/repo/.git");
        let mut view = View {
            history,
            drawer_open: true,
            drawer_git: true,
            ..Default::default()
        };
        view.normalize_focus();
        super::super::handle_mapped_key(
            &mut browser,
            &mut view,
            crossterm::event::KeyCode::Down.into(),
        );
        let preview = view.session_preview.get_mut();
        preview.key = Some(key.clone());
        preview
            .terminals
            .launch_preview(
                &crate::domain::LaunchCommand {
                    executable: "/bin/sleep".into(),
                    args: vec!["30".into()],
                    cwd: folder.path().into(),
                    env: vec![],
                },
                key.clone(),
                "Preview".into(),
            )
            .unwrap();
        let mut display = Terminal::new(TestBackend::new(160, 40)).unwrap();
        let mut router = Router::default();
        router.publish(render(&mut display, &browser, &view), &mut view);
        assert!(
            !router
                .hits
                .targets
                .iter()
                .any(|(_, target)| matches!(target, Target::Preview(_) | Target::Terminal(_)))
        );
        assert!(
            router
                .hits
                .targets
                .iter()
                .any(|(_, target)| matches!(target, Target::Git(..)))
        );
        assert!(view.terminals.borrow().active.is_none());
        view.session_preview.get_mut().shutdown().await;
        view.terminals.get_mut().shutdown().await;
    }

    #[tokio::test]
    async fn wrapped_branch_row_click_selects_and_double_click_copies() {
        use crate::{
            git::{RefKind, RefLabel},
            git_sessions::{Selection, tests::fixture},
        };
        let (mut browser, mut history) = fixture().await;
        super::super::select_git_fixture(&mut browser, "/repo/.git");
        let name = format!("origin/feature/{}", "long-name-".repeat(12));
        history.set_references(std::collections::BTreeMap::from([(
            "head".into(),
            vec![RefLabel {
                kind: RefKind::Remote,
                name: name.clone(),
            }],
        )]));
        let mut view = View {
            history,
            drawer_open: true,
            drawer_git: true,
            ..Default::default()
        };
        super::super::seed_workspace(&browser, &mut view);
        view.normalize_focus();
        let mut display = Terminal::new(TestBackend::new(80, 30)).unwrap();
        let mut router = Router::default();
        router.publish(render(&mut display, &browser, &view), &mut view);
        let wrapped = router
            .hits
            .targets
            .iter()
            .find(|(_, target)| matches!(target, Target::Git(_, Selection::Branch(_), 1)))
            .unwrap()
            .0;
        let down = event(Kind::Down(MouseButton::Left), wrapped.x + 2, wrapped.y);
        assert_eq!(
            router.dispatch(down, &mut browser, &mut view),
            Some(Action::Continue)
        );
        assert_eq!(
            view.git_sessions.get_mut().branch_name(),
            Some(name.as_str())
        );
        assert!(view.git_branch_copy_request.is_none());
        router.publish(render(&mut display, &browser, &view), &mut view);
        let up = event(Kind::Up(MouseButton::Left), down.column, down.row);
        router.dispatch(up, &mut browser, &mut view);
        assert_eq!(
            router.dispatch(down, &mut browser, &mut view),
            Some(Action::Continue)
        );
        assert_eq!(
            view.git_branch_copy_request.take().as_deref(),
            Some(name.as_str())
        );
    }

    #[test]
    fn scrolled_rows_resolve_to_the_identity_that_was_drawn() {
        let mut browser = entry_fixture(12, 1);
        let mut view = View::default();
        view.show_workspace_tab(1);
        let id = launch_folder_terminal(&view, Path::new("/tmp"), "Only terminal");
        view.terminals.get_mut().active = None;
        view.selected_session_terminal = Some(id);
        let mut display = Terminal::new(TestBackend::new(90, 32)).unwrap();
        let mut pointer = Router::default();
        let hits = render(&mut display, &browser, &view);
        let terminal_row = hits
            .targets
            .iter()
            .find(|(_, t)| t == &Target::TerminalRow(id))
            .unwrap()
            .0;
        let (saved_area, last) = hits
            .targets
            .iter()
            .rev()
            .find_map(|(area, target)| match target {
                Target::Session(key) => Some((*area, key.clone())),
                _ => None,
            })
            .unwrap();
        let row = event(
            Kind::Down(MouseButton::Left),
            saved_area.x + 1,
            saved_area.y,
        );
        assert_eq!(hits.hit(row), Some(&Target::Session(last.clone())));
        assert_eq!(
            hits.hit(event(row.kind, terminal_row.x, terminal_row.y)),
            Some(&Target::TerminalRow(id))
        );
        for x in [terminal_row.x - 1, terminal_row.right()] {
            assert_eq!(
                hits.hit(event(row.kind, x, row.row)),
                Some(&Target::Barrier)
            );
        }
        assert_eq!(
            hits.hit(event(row.kind, row.column, terminal_row.bottom())),
            Some(&Target::Barrier)
        );
        pointer.publish(hits, &mut view);
        browser.remove_session(&last);
        assert_eq!(pointer.target(row), Some(Target::Session(last)));
        let selected = browser.selected.clone();
        assert!(
            !pointer
                .dispatch(
                    event(Kind::Moved, row.column, row.row),
                    &mut browser,
                    &mut view
                )
                .is_some()
        );
        assert_eq!(browser.selected, selected);
        assert!(matches!(
            pointer.dispatch(row, &mut browser, &mut view),
            Some(Action::Continue)
        ));
        assert_eq!(browser.selected, selected);
        assert!(pointer.down.is_none());
        view.help = true;
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        assert!(!matches!(pointer.target(row), Some(Target::Session(_))));
        assert_eq!(pointer.target(event(row.kind, 0, 0)), Some(Target::Barrier));
        pointer.invalidate(&mut view);
        assert_eq!(pointer.target(row), None);
    }

    #[tokio::test]
    async fn ambiguous_folder_terminals_open_the_list_without_attaching() {
        use crate::{
            browser::Update,
            domain::RuntimeStatus,
            git_sessions::tests::{add_session, fixture},
        };
        let (mut browser, _) = fixture().await;
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path();
        let path = folder.to_str().unwrap();
        browser
            .repositories
            .get_mut(Path::new("/repo/.git"))
            .unwrap()
            .worktrees[1]
            .path = folder.into();
        let first = add_session(
            &mut browser,
            "First",
            path,
            path,
            "/repo/.git",
            RuntimeStatus::Idle,
            1,
        );
        let second = add_session(
            &mut browser,
            "Second",
            path,
            path,
            "/repo/.git",
            RuntimeStatus::Running,
            2,
        );
        browser.open_folder(folder.into());
        browser.toggle_folder_focus();
        let mut view = View::default();
        view.toggle_drawer();
        let title = crate::inline_terminal::titles::untitled(folder);
        let first_terminal = launch_folder_terminal(&view, folder, &title);
        launch_folder_terminal(&view, folder, &title);
        view.sync_terminal_folders(&mut browser);
        browser.apply(Update::Live {
            generation: browser.generation,
            source: 0,
            poll_started: Instant::now(),
            statuses: [
                (first.clone(), RuntimeStatus::Idle),
                (second, RuntimeStatus::Running),
            ]
            .into(),
            titles: [(first.clone(), "Renamed conversation".into())].into(),
            sessions: Default::default(),
            folders: Default::default(),
            unsaved: Default::default(),
            error: None,
        });
        assert!(view.folder_rows(&browser).iter().any(|r| matches!(r, FolderPaneRow::Conversation { key, title, .. } if *key == first && title == "Renamed conversation")));
        let mut display = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut router = Router::default();
        router.publish(render(&mut display, &browser, &view), &mut view);
        assert!(!router.hits.targets.iter().any(|(_, target)| matches!(
            target, Target::FolderTerminals(path) if path == Path::new(folder)
        )));
        assert!(view.chooser_open());
        assert!(view.terminals.borrow().active.is_some());
        assert!(
            view.terminals
                .borrow()
                .open_terminals()
                .any(|terminal| terminal.id == first_terminal)
        );
        view.terminals.get_mut().shutdown().await;
    }

    #[test]
    fn new_session_button_uses_the_displayed_folder_on_click() {
        for count in [0, 2, 30] {
            let mut browser = entry_fixture(count, 1);
            let mut view = View::default();
            view.show_workspace_tab(1);
            if count == 30 {
                view.mouse_scroll.set(Surface::Sessions, usize::MAX);
            }
            let mut display = Terminal::new(TestBackend::new(100, 30)).unwrap();
            let mut router = Router::default();
            router.publish(render(&mut display, &browser, &view), &mut view);
            let folder = browser.folder.clone();
            let row = router
                .hits
                .targets
                .iter()
                .find(|(_, t)| {
                    matches!(
                        t,
                        Target::Dialog(
                            super::super::DialogOwner::Search,
                            crate::modal::Control::Button(_, "New session"),
                            _
                        )
                    )
                })
                .unwrap()
                .0;
            let down = event(Kind::Down(MouseButton::Left), row.x + 1, row.y);
            let up = event(Kind::Up(MouseButton::Left), down.column, down.row);
            assert_eq!(
                router.dispatch(down, &mut browser, &mut view),
                Some(Action::Continue)
            );
            assert_eq!(
                router.dispatch(up, &mut browser, &mut view),
                Some(Action::Continue)
            );
            assert!(view.new_session_dialog);
            assert_eq!(view.creation_folder.as_deref(), Some(Path::new("/tmp")));
            crate::tui::handle_key(
                &mut browser,
                &mut view,
                crossterm::event::KeyCode::Esc.into(),
            );
            if count > 0 {
                let key = browser.visible()[0].key.clone();
                assert!(select_target(
                    &Target::Session(key),
                    &mut browser,
                    &mut view
                ));
                assert!(!view.session_create_selected(&browser));
            }
            browser.select_folder(FolderFilter::Unknown);
            assert!(!select_target(
                &Target::CreateSession(folder),
                &mut browser,
                &mut view
            ));
        }
    }

    #[test]
    fn activation_requires_two_clicks_on_the_same_current_session() {
        let mut browser = entry_fixture(2, 1);
        let mut view = View::default();
        view.show_workspace_tab(1);
        let mut pointer = Router::default();
        let mut display = Terminal::new(TestBackend::new(90, 24)).unwrap();
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        let second = browser.visible()[1].key.clone();
        let rect = pointer
            .hits
            .targets
            .iter()
            .find(|(_, t)| *t == Target::Session(second.clone()))
            .unwrap()
            .0;
        let send = |router: &mut Router, b: &mut Browser, v: &mut View, kind| {
            router.dispatch(event(kind, rect.x + 2, rect.y), b, v)
        };
        let down = Kind::Down(MouseButton::Left);
        let up = Kind::Up(MouseButton::Left);
        assert!(matches!(
            send(&mut pointer, &mut browser, &mut view, down),
            Some(Action::Continue)
        ));
        assert_eq!(browser.selected.as_ref(), Some(&second));
        send(
            &mut pointer,
            &mut browser,
            &mut view,
            Kind::Drag(MouseButton::Left),
        );
        send(&mut pointer, &mut browser, &mut view, up);
        assert!(pointer.click.is_none());
        send(&mut pointer, &mut browser, &mut view, down);
        send(&mut pointer, &mut browser, &mut view, up);
        pointer.click.as_mut().unwrap().1 -= Duration::from_secs(1);
        assert!(matches!(
            send(&mut pointer, &mut browser, &mut view, down),
            Some(Action::Continue)
        ));
        send(&mut pointer, &mut browser, &mut view, up);
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        assert!(matches!(
            send(&mut pointer, &mut browser, &mut view, down),
            Some(Action::ResumeSelected)
        ));
    }

    #[test]
    fn disclosure_toggles_only_its_folder_and_disabled_menu_entries_stay_open() {
        let mut browser = entry_fixture(2, 1);
        browser.open_folder("/tmp/child".into());
        let mut view = View::default();
        view.toggle_drawer();
        let mut pointer = Router::default();
        let mut display = Terminal::new(TestBackend::new(140, 35)).unwrap();
        let parent = FolderFilter::Path("/tmp".into());
        for expanded in [false, true] {
            pointer.publish(render(&mut display, &browser, &view), &mut view);
            let rect = pointer
                .hits
                .targets
                .iter()
                .find(|(_, t)| *t == Target::Disclosure(parent.clone()))
                .unwrap()
                .0;
            pointer.dispatch(
                event(Kind::Down(MouseButton::Left), rect.x, rect.y),
                &mut browser,
                &mut view,
            );
            assert_eq!(browser.folder, parent);
            assert_eq!(browser.expanded.contains(Path::new("/tmp")), expanded);
            assert!(view.drawer_open);
        }
        browser.select_folder(FolderFilter::Unknown);
        super::super::open_help(&browser, &mut view);
        view.help_query = "Create new session".into();
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        assert!(
            !pointer
                .hits
                .targets
                .iter()
                .any(|(_, target)| *target == Target::Menu(Command::Create))
        );
        assert!(view.help);
    }

    #[test]
    fn delete_menu_click_requests_review_for_the_clicked_session() {
        let mut browser = entry_fixture(2, 1);
        browser.state_path = Some("/example/state.json".into());
        let key = browser.visible()[1].key.clone();
        let mut view = View::default();
        view.show_workspace_tab(1);
        let mut pointer = Router::default();
        let mut display = Terminal::new(TestBackend::new(140, 35)).unwrap();
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        let row = pointer
            .hits
            .targets
            .iter()
            .find(|(_, t)| *t == Target::Session(key.clone()))
            .unwrap()
            .0;
        pointer.dispatch(
            event(Kind::Down(MouseButton::Right), row.x, row.y),
            &mut browser,
            &mut view,
        );
        assert!(view.help);
        view.help_query = "Delete session".into();
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        let row = pointer
            .hits
            .targets
            .iter()
            .find(|(_, t)| *t == Target::Menu(Command::DeleteSession))
            .unwrap()
            .0;
        assert!(matches!(
            pointer.dispatch(
                event(Kind::Down(MouseButton::Left), row.x, row.y),
                &mut browser,
                &mut view
            ),
            Some(Action::OpenSessionDelete)
        ));
        assert_eq!(browser.selected, Some(key.clone()));
        assert!(browser.saved_session(&key).is_some());
    }

    #[test]
    fn terminal_drag_survives_repaint_and_ends_at_the_owner() {
        let mut browser = entry_fixture(1, 1);
        let mut view = View::default();
        let id = launch_folder_terminal(&view, Path::new("/tmp"), "Coding");

        let mut display = Terminal::new(TestBackend::new(140, 35)).unwrap();
        let mut pointer = Router::default();
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        let area = view.terminals.get_mut().area;
        assert_eq!(area.x, 0);
        let press = event(Kind::Down(MouseButton::Left), area.x + 1, area.y + 1);
        let drag = event(Kind::Drag(MouseButton::Left), 0, 0);
        let release = event(Kind::Up(MouseButton::Left), 0, 0);
        assert!(pointer.dispatch(press, &mut browser, &mut view).is_some());
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        assert_eq!(pointer.target(drag), Some(Target::Terminal(id)));
        assert!(pointer.dispatch(drag, &mut browser, &mut view).is_some());
        assert!(pointer.dispatch(release, &mut browser, &mut view).is_some());
        assert!(!view.terminals.get_mut().mouse_pressed(id));
        assert!(!pointer.dispatch(release, &mut browser, &mut view).is_some());

        assert!(pointer.dispatch(press, &mut browser, &mut view).is_some());
        view.help = true;
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        assert!(!view.terminals.get_mut().mouse_pressed(id));
        assert!(!pointer.dispatch(release, &mut browser, &mut view).is_some());
    }
    #[test]
    fn session_navigation_search_mouse_and_keyboard_preserve_source_on_failed_jump() {
        super::super::session_navigation::tests::paired_session(
            |browser, view, first, _, id, key| {
                view.editing = true;
                view.search_query = "Session".into();
                view.search_selected = Some(key.clone());
                let original = browser.selected.clone();
                let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
                let mut router = Router::default();
                router.publish(render(&mut terminal, browser, view), view);
                let area = router
                    .hits
                    .targets
                    .iter()
                    .find(|(_, target)| *target == Target::Search(key.clone()))
                    .unwrap()
                    .0;
                for kind in [Kind::Down(MouseButton::Left), Kind::Up(MouseButton::Left)] {
                    router.dispatch(event(kind, area.x, area.y), browser, view);
                }
                assert!(view.session_jump_failure.is_some());
                assert!(view.editing);
                assert_eq!(browser.selected, original);
                assert_eq!(
                    first.destination(id).unwrap(),
                    crate::terminal_host::DestinationLookup::Here
                );
                super::super::handle_mapped_key(
                    browser,
                    view,
                    crossterm::event::KeyCode::Esc.into(),
                );

                super::super::handle_mapped_key(
                    browser,
                    view,
                    crossterm::event::KeyCode::Enter.into(),
                );
                assert!(view.session_jump_failure.is_some());
                assert!(view.editing);
                assert_eq!(view.search_selected, Some(key));
                assert_eq!(browser.selected, original);
            },
        );
    }
}
