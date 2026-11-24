//! Mouse routing uses only geometry and identities from the last completed draw.
use super::{Action, FolderFilter, FolderPaneRow};
use super::{Browser, Command, View, attention, execute_command, preview_runtime};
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
    Folder(FolderFilter),
    Child(FolderFilter, SessionKey),
    Disclosure(FolderFilter),
    Git(PathBuf, crate::git_sessions::Selection),
    GitPane,
    FolderPane,
    Drawer,
    Search(SessionKey),
    Menu(Command),
    Worktree(PathBuf),
    OpenSession(SessionKey),
    Source(usize),
    Tab(usize),
    Path(PathBuf, bool),
    PreviewCommand(bool),
    GitCommand(Command),
    Terminal(u64),
    Preview(SessionKey),
    Attention(attention::Control),
    Actions,
    Bindings,
    Setup,
    Review,
    Barrier,
}

pub(super) fn folder_target(row: &FolderPaneRow) -> Target {
    match row {
        FolderPaneRow::Folder(folder) => Target::Folder(folder.filter.clone()),
        FolderPaneRow::Conversation { group, key, .. } => Target::Child(group.clone(), key.clone()),
    }
}

#[derive(Default)]
pub(crate) struct HitMap(Vec<(Rect, Target)>);

impl HitMap {
    pub(super) fn add(&mut self, rect: Rect, target: Target) {
        if !rect.is_empty() {
            self.0.push((rect, target));
        }
    }

    pub(crate) fn commit_tab(&mut self, area: Rect, tab: usize) {
        self.add(area, Target::Tab(tab));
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
        self.0.clear();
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
        self.0
            .iter()
            .rev()
            .find(|(area, _)| area.contains((event.column, event.row).into()))
            .map(|(_, target)| target)
    }
}

#[derive(Default)]
pub(super) struct Router {
    hits: HitMap,
    // A completed click arms the second press on the same rendered item.
    down: Option<Target>,
    click: Option<(Target, Instant)>,
    // Capture only a press that started a local selection or a child mouse gesture.
    pressed: Option<(u64, MouseButton, Rect)>,
}

impl Router {
    pub(super) fn clear_click(&mut self) {
        self.down = None;
        self.click = None;
    }

    pub(super) fn invalidate(&mut self, view: &mut View) {
        self.clear_click();
        self.publish(HitMap::default(), view);
    }

    pub(super) fn publish(&mut self, hits: HitMap, view: &mut View) {
        if let Some((id, _, rect)) = self.pressed
            && !hits.0.contains(&(rect, Target::Terminal(id)))
        {
            self.pressed = None;
            view.terminals.get_mut().cancel_mouse(id);
        }
        if self
            .down
            .as_ref()
            .or_else(|| self.click.as_ref().map(|(t, _)| t))
            .is_some_and(|t| !hits.0.iter().any(|(_, target)| target == t))
        {
            self.clear_click();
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
        let hit = self.hits.hit(event);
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
            Some(Target::Drawer) if event.kind == Kind::Down(MouseButton::Left) => {
                Some(execute_command(Command::ToggleDrawer, browser, view))
            }
            Some(Target::PreviewCommand(edit)) if event.kind == Kind::Down(MouseButton::Left) => {
                if edit {
                    if let Some(owner) = view.checkout_preview_owner(browser) {
                        view.checkout_preview.press(owner, true);
                    }
                    Some(Action::Continue)
                } else {
                    Some(super::preview_shortcut(browser, view))
                }
            }
            Some(Target::GitCommand(command))
                if event.kind == Kind::Down(MouseButton::Left) && view.git_zoomed =>
            {
                Some(execute_command(command, browser, view))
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
            Some(Target::Actions) if event.kind == Kind::Down(MouseButton::Left) => {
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
            Some(Target::Attention(control)) if event.kind == Kind::Down(MouseButton::Left) => {
                attention::click(control, browser, view);
                Some(Action::Continue)
            }
            Some(Target::Setup) if event.kind != Kind::Moved => {
                view.checkout_preview
                    .input(Event::Mouse(event), |owner| preview_runtime(browser, owner));
                Some(Action::Continue)
            }
            Some(Target::Review) if event.kind != Kind::Moved => {
                view.checkout_preview.review_input(Event::Mouse(event));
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

impl Target {
    fn has_context_menu(&self) -> bool {
        matches!(
            self,
            Self::Folder(_)
                | Self::Child(..)
                | Self::Session(_)
                | Self::TerminalRow(_)
                | Self::Git(..)
        )
    }
    fn is_browse_target(&self) -> bool {
        self.has_context_menu()
            || matches!(
                self,
                Self::Disclosure(_)
                    | Self::GitPane
                    | Self::FolderPane
                    | Self::Menu(_)
                    | Self::Search(_)
                    | Self::Worktree(_)
                    | Self::OpenSession(_)
                    | Self::Source(_)
                    | Self::Path(..)
            )
    }
}

fn select_target(target: &Target, browser: &mut Browser, view: &mut View) -> bool {
    let drawer = match target {
        Target::Session(_) | Target::TerminalRow(_) => Some(false),
        Target::Folder(_)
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
        if view.drawer_open != drawer {
            view.toggle_drawer();
        }
        if view.modal_open() {
            return false;
        }
        if drawer {
            view.drawer_git = matches!(target, Target::Git(..) | Target::GitPane);
        }
        view.git_details_focused = false;
        view.normalize_focus();
    }
    if let Some(folder) = preview_folder {
        browser.query.clear();
        browser.select_folder(folder);
    }
    match target {
        Target::Session(key) if browser.visible().iter().any(|s| s.key == *key) => {
            browser.selected = Some(key.clone());
            view.selected_session_terminal = None;
        }
        Target::TerminalRow(id)
            if super::session_terminal_rows(browser, view, &browser.visible())
                .iter()
                .any(|t| t.id == *id) =>
        {
            view.selected_session_terminal = Some(*id)
        }
        Target::Folder(_) | Target::Child(..) | Target::Disclosure(_) => {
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
        Target::Git(repo, key)
            if view.history.repository().as_ref() == Some(repo)
                && !super::git_preview_blocked(browser, view) =>
        {
            let presentation = view.git_sessions.get_mut();
            presentation.sync(browser, &view.history);
            return presentation.select_key(key, &mut view.history);
        }
        Target::GitPane | Target::FolderPane => {}
        Target::Search(key)
            if view.editing
                && browser
                    .search_results(&view.search_query)
                    .iter()
                    .any(|s| s.key == *key) =>
        {
            view.search_selected = Some(key.clone());
            view.search_control = 0;
        }
        Target::OpenSession(key) if browser.open_sessions().iter().any(|(s, _)| s.key == *key) => {
            let Some(p) = view.open_sessions.as_mut() else {
                return false;
            };
            p.selected = Some(key.clone());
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
            let fields = if let Some(m) = &mut view.folder_move {
                m.picker.as_mut().map(|picker| (picker, &mut m.input))
            } else if let Some(m) = &mut view.relink {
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
    fn scrolled_rows_resolve_to_the_identity_that_was_drawn() {
        let mut browser = entry_fixture(12, 1);
        let mut view = View::default();
        let id = launch_folder_terminal(&view, Path::new("/tmp"), "Only terminal");
        view.terminals.get_mut().active = None;
        view.selected_session_terminal = Some(id);
        let mut display = Terminal::new(TestBackend::new(90, 15)).unwrap();
        let mut pointer = Router::default();
        let hits = render(&mut display, &browser, &view);
        let terminal_row = hits
            .0
            .iter()
            .find(|(_, t)| t == &Target::TerminalRow(id))
            .unwrap()
            .0;
        let last = browser.visible().last().unwrap().key.clone();
        let row = event(
            Kind::Down(MouseButton::Left),
            terminal_row.x + 1,
            terminal_row.y - 1,
        );
        assert_eq!(hits.hit(row), Some(&Target::Session(last.clone())));
        assert_eq!(
            hits.hit(event(row.kind, terminal_row.x, terminal_row.y + 2)),
            Some(&Target::TerminalRow(id))
        );
        for x in [terminal_row.x - 1, terminal_row.right()] {
            assert_eq!(hits.hit(event(row.kind, x, row.row)), None);
        }
        assert_eq!(
            hits.hit(event(row.kind, row.column, terminal_row.bottom())),
            None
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
        assert_eq!(pointer.target(row), Some(Target::Barrier));
        assert_eq!(pointer.target(event(row.kind, 0, 0)), Some(Target::Barrier));
        pointer.invalidate(&mut view);
        assert_eq!(pointer.target(row), None);
    }

    #[test]
    fn activation_requires_two_clicks_on_the_same_current_session() {
        let mut browser = entry_fixture(2, 1);
        let mut view = View::default();
        let mut pointer = Router::default();
        let mut display = Terminal::new(TestBackend::new(90, 24)).unwrap();
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        let second = browser.visible()[1].key.clone();
        let rect = pointer
            .hits
            .0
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
                .0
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
        let rect = pointer
            .hits
            .0
            .iter()
            .find(|(_, t)| *t == Target::Menu(Command::Create))
            .unwrap()
            .0;
        assert!(matches!(
            pointer.dispatch(
                event(Kind::Down(MouseButton::Left), rect.x, rect.y),
                &mut browser,
                &mut view
            ),
            Some(Action::Continue)
        ));
        assert!(view.help);
    }

    #[test]
    fn delete_menu_click_requests_review_for_the_clicked_session() {
        let mut browser = entry_fixture(2, 1);
        browser.state_path = Some("/example/state.json".into());
        let key = browser.visible()[1].key.clone();
        let mut view = View::default();
        let mut pointer = Router::default();
        let mut display = Terminal::new(TestBackend::new(140, 35)).unwrap();
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        let row = pointer
            .hits
            .0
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
            .0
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
    fn attention_footer_only_activates_on_left_press() {
        let mut browser = entry_fixture(1, 1);
        let mut view = View::default();
        view.attention.enabled = true;
        let mut pointer = Router::default();
        let mut display = Terminal::new(TestBackend::new(90, 15)).unwrap();
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        assert!(
            !pointer
                .dispatch(event(Kind::Moved, 1, 14), &mut browser, &mut view)
                .is_some()
        );
        assert!(view.attention.enabled);
        assert!(
            pointer
                .dispatch(
                    event(Kind::Down(MouseButton::Left), 1, 14),
                    &mut browser,
                    &mut view
                )
                .is_some()
        );
        assert!(!view.attention.enabled);
    }

    #[test]
    fn terminal_drag_survives_repaint_and_ends_at_the_owner() {
        let mut browser = entry_fixture(1, 1);
        let mut view = View::default();
        let id = launch_folder_terminal(&view, Path::new("/tmp"), "Coding");
        view.toggle_drawer();
        let mut display = Terminal::new(TestBackend::new(140, 35)).unwrap();
        let mut pointer = Router::default();
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        let area = view.terminals.get_mut().area;
        assert!(area.x > 0);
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
}
