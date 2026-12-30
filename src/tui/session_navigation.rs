use std::{
    io,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{Frame, layout::Rect, widgets::Paragraph};

#[cfg(test)]
use super::OpenSessionPicker;
use super::{Action, Browser, Command, MenuEntry, View};
use crate::{
    domain::SessionKey,
    inline_terminal::Manager,
    modal,
    session_focus::{self, FocusError},
    terminal_host::{
        Destination, DestinationLookup, NavigationTarget, PlatformRegistration, StopConfirmation,
        SwapSource, SwappedView,
    },
};

const PLATFORM_DISCOVERY_ATTEMPTS: u8 = 4;
const PLATFORM_DISCOVERY_RETRY_DELAY: Duration = Duration::from_millis(150);

pub(super) struct PlatformDiscovery {
    attempts_left: u8,
    retry_at: Option<Instant>,
}

impl Default for PlatformDiscovery {
    fn default() -> Self {
        Self {
            attempts_left: PLATFORM_DISCOVERY_ATTEMPTS,
            retry_at: None,
        }
    }
}

impl PlatformDiscovery {
    pub(super) fn retry_deadline(&self) -> Option<Instant> {
        self.retry_at
    }

    pub(super) fn register_after_draw(
        &mut self,
        terminals: &mut Manager,
        displayed: Option<u64>,
        workspace_open: bool,
        title: &mut super::window_title::WindowTitle,
    ) -> io::Result<()> {
        self.register_with(
            terminals,
            displayed.is_some() || workspace_open,
            Instant::now,
            || {
                let result = session_focus::discover_current();
                // Some terminal multiplexers forward OSC 2 but ignore the
                // title stack. Restore even after a timed-out probe.
                let _ = title.restore_after_probe(&mut io::stdout().lock());
                result
            },
        )
    }

    fn register_with(
        &mut self,
        terminals: &mut Manager,
        eligible: bool,
        clock: impl Fn() -> Instant,
        discover: impl FnOnce() -> Result<PlatformRegistration, FocusError>,
    ) -> io::Result<()> {
        if !eligible {
            self.retry_at = None;
            return Ok(());
        }
        if self.attempts_left == 0 || self.retry_at.is_some_and(|retry_at| clock() < retry_at) {
            return Ok(());
        }
        self.attempts_left -= 1;
        self.retry_at = None;
        match discover() {
            Ok(registration) => {
                self.attempts_left = 0;
                terminals.register_view(Some(registration))?;
            }
            Err(FocusError::Platform | FocusError::Stale) if self.attempts_left > 0 => {
                self.retry_at = Some(clock() + PLATFORM_DISCOVERY_RETRY_DELAY);
            }
            Err(_) => self.attempts_left = 0,
        }
        Ok(())
    }
}

/// Revalidate the destination immediately before platform activation.
pub(super) fn focus_session_destination(
    terminals: &Manager,
    destination: &Destination,
    mut still_eligible: impl FnMut() -> bool,
) -> Result<(), FocusError> {
    let registration = destination
        .platform
        .as_ref()
        .ok_or(FocusError::Unsupported)?;
    session_focus::focus_if(registration, || {
        still_eligible()
            && terminals
                .revalidate_destination(destination.clone())
                .unwrap_or(false)
    })
}

pub(super) fn menu_entries(browser: &Browser, view: &View) -> Vec<MenuEntry> {
    let terminals = view.terminals.borrow();
    let id = if let Some(picker) = &view.open_sessions {
        let rows = super::activity::rows(browser, &view.stop_rows);
        picker
            .target(&rows)
            .and_then(|row| terminals.hosted_session_id(&row.session.key))
    } else {
        match view.context() {
            1 if view.drawer_open => view.selected_session_terminal.or_else(|| {
                super::panel_session_key(browser, view)
                    .ok()
                    .flatten()
                    .and_then(|key| terminals.hosted_session_id(&key))
            }),
            1 => {
                if terminals.visible {
                    terminals.active
                } else {
                    view.selected_session_terminal(browser)
                        .or_else(|| terminals.hosted_session_id(browser.selected.as_ref()?))
                }
            }
            _ => super::panel_session_key(browser, view)
                .ok()
                .flatten()
                .and_then(|key| terminals.hosted_session_id(&key)),
        }
    };
    let Some(id) = id else {
        return Vec::new();
    };
    let Ok(DestinationLookup::Elsewhere(destination)) = terminals.destination(id) else {
        return Vec::new();
    };
    if !destination
        .platform
        .as_ref()
        .is_some_and(session_focus::recognizes_registration)
    {
        return Vec::new();
    }
    let section = match view.context() {
        _ if view.open_sessions.is_some() => "Activity panel",
        0 => "Projects",
        1 => "Search",
        _ => "Git",
    };
    let source = terminals.swap_source(terminals.displayed_terminal());
    [
        Some((Command::MoveToSession(id), "Move to")),
        source.map(|source| (Command::SwapSession(id, source), "Swap Here")),
        Some((Command::SpectateSession(id), "Spectate here")),
    ]
    .into_iter()
    .flatten()
    .map(|(command, label)| MenuEntry {
        command,
        section,
        group: section,
        destination: Some(destination.clone()),
        shortcut: String::new(),
        label,
    })
    .collect()
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum OpenOutcome {
    Opened,
    Jumped,
    Failed,
}

pub(super) fn open_local(browser: &mut Browser, view: &mut View) {
    view.open_sessions = None;
    view.worktree_picker = None;
    view.editing = false;
    view.folder_navigation.selected_child = None;
    view.folder_navigation.return_from_sessions = None;
    super::show_session_terminal(browser, view);
}

fn open_error(view: &mut View, error: io::Error) -> OpenOutcome {
    view.message = Some(format!("Could not open session: {error}"));
    OpenOutcome::Failed
}

pub(super) fn open(browser: &mut Browser, view: &mut View, id: u64) -> OpenOutcome {
    open_key(browser, view, id, None)
}

pub(super) fn open_key(
    browser: &mut Browser,
    view: &mut View,
    id: u64,
    key: Option<&SessionKey>,
) -> OpenOutcome {
    open_target(browser, view, NavigationTarget::new(id, key))
}

pub(super) fn open_target(
    browser: &mut Browser,
    view: &mut View,
    target: NavigationTarget,
) -> OpenOutcome {
    open_with_focus(browser, view, target, |terminals, destination| {
        focus_session_destination(terminals, destination, || true)
    })
}

fn open_with_focus(
    browser: &mut Browser,
    view: &mut View,
    target: NavigationTarget,
    focus: impl FnOnce(&Manager, &Destination) -> Result<(), FocusError>,
) -> OpenOutcome {
    let id = target.id;
    if !view.terminals.borrow().is_hosted() {
        super::open_terminal(view, id);
        if view.message.is_some() {
            return OpenOutcome::Failed;
        }
        open_local(browser, view);
        return OpenOutcome::Opened;
    }

    let attachment = view.terminals.borrow_mut().open_existing(target, false);
    match attachment {
        Ok(None) => {
            open_local(browser, view);
            OpenOutcome::Opened
        }
        Ok(Some(destination)) => {
            let handoff = destination
                .key
                .clone()
                .and_then(|selected| super::workspace_transfer::outgoing(browser, view, selected));
            let transfer = handoff.is_some();
            let result = {
                let terminals = view.terminals.borrow();
                focus(&terminals, &destination).and_then(|()| {
                    if let Some(state) = handoff
                        && !terminals
                            .send_workspace_handoff(destination.clone(), state)
                            .map_err(|_| FocusError::Platform)?
                    {
                        return Err(FocusError::Stale);
                    }
                    Ok(())
                })
            };
            match result {
                Ok(()) => {
                    if transfer {
                        if view.terminals.borrow().active.is_some() {
                            view.toggle_drawer();
                            super::workspace_transfer::restore_if_closed(browser, view);
                        } else {
                            view.show_workspace_tab(1);
                            view.show_workspace_tab(0);
                            view.search_query.clear();
                            view.search_selected = None;
                        }
                    }
                    OpenOutcome::Jumped
                }
                Err(error) => {
                    view.session_jump_failure = Some(JumpFailure {
                        target: destination.navigation_target(),
                        error,
                        retry: transfer,
                        focus: usize::from(transfer),
                    });
                    OpenOutcome::Failed
                }
            }
        }
        Err(error) => open_error(view, error),
    }
}

pub(super) fn open_conversation_terminal(
    browser: &mut Browser,
    view: &mut View,
    id: u64,
    key: SessionKey,
) -> Action {
    if open_key(browser, view, id, Some(&key)) == OpenOutcome::Opened {
        browser.selected = Some(key);
    }
    Action::Continue
}

pub(super) fn spectate(browser: &mut Browser, view: &mut View, target: NavigationTarget) {
    let result = view.terminals.borrow_mut().spectate(target);
    match result {
        Ok(()) => open_local(browser, view),
        Err(error) => {
            open_error(view, error);
        }
    }
}

pub(super) fn launch(
    browser: &mut Browser,
    view: &mut View,
    command: &crate::domain::LaunchCommand,
    key: Option<SessionKey>,
    title: String,
    only_if_empty: bool,
) -> io::Result<OpenOutcome> {
    let launch = view.terminals.borrow_mut().launch_for_navigation(
        command,
        key.clone(),
        title,
        only_if_empty,
    )?;
    Ok(match launch {
        Some(id) => open_key(browser, view, id, key.as_ref()),
        None => OpenOutcome::Opened,
    })
}

pub(super) fn manager_display(view: &View) -> Option<u64> {
    view.terminals.borrow().displayed_terminal()
}

pub(super) fn swap(view: &mut View, source: SwapSource, destination: Destination) {
    if view.terminals.borrow().swap_source(manager_display(view)) != Some(source) {
        view.message = Some("The displayed sessions changed. Reopen Actions and try again.".into());
        return;
    }
    if let Err(error) = view.terminals.get_mut().swap(source, destination) {
        view.message = Some(format!("Could not swap sessions: {error}"));
    }
}

pub(super) fn apply_swap(browser: &mut Browser, view: &mut View, swap: SwappedView) {
    let follows_outgoing = |modal: &crate::session_release_ui::Modal| {
        modal
            .pending_target()
            .is_some_and(|target| Some(&target.session.key) == swap.outgoing_key.as_ref())
    };
    if view.session_release.as_ref().is_some_and(follows_outgoing) {
        view.session_release = None;
    }
    if view
        .swapped_session_release
        .as_ref()
        .is_some_and(follows_outgoing)
    {
        view.swapped_session_release = None;
    }

    view.select_dialog_area(view.drawer_open);
    view.help = false;
    let active = view.terminals.get_mut().active;
    if active.is_some() {
        open_local(browser, view);
    } else {
        view.open_sessions = None;
        view.worktree_picker = None;
        view.show_workspace_tab(0);
    }
    // Opening the incoming terminal can switch from drawer to main dialogs.
    view.help = false;
    view.open_sessions = None;
    if let Some(stop) = swap.stop {
        view.swapped_session_release =
            Some(crate::session_release_ui::Modal::from_confirmation(stop));
    }
    show_swapped_stop(view);
}

pub(super) fn show_swapped_stop(view: &mut View) {
    if view.session_release.is_none() {
        view.session_release = view.swapped_session_release.take();
    }
}

pub(super) fn displayed_stop(view: &View, id: Option<u64>) -> Option<StopConfirmation> {
    let terminals = view.terminals.borrow();
    let terminal = terminals
        .open_terminals()
        .find(|terminal| Some(terminal.id) == id)?;
    let key = terminals.conversation_key(terminal)?;
    [&view.session_release, &view.swapped_session_release]
        .into_iter()
        .flatten()
        .find_map(|modal| modal.stop_confirmation(key))
}

pub(super) fn consume_stop_confirmation(view: &mut View) -> bool {
    let Some(target) = view
        .session_release
        .as_ref()
        .and_then(|modal| modal.pending_target())
    else {
        return true;
    };
    match view.terminals.get_mut().begin_stop(&target.session.key) {
        Ok(valid) => valid,
        Err(error) => {
            view.message = Some(format!("Could not update the Stop confirmation: {error}"));
            false
        }
    }
}

// Use the command host's reply to distinguish a reuse from a preview promotion.
pub(super) fn reuse(
    browser: &mut Browser,
    view: &mut View,
    key: &SessionKey,
) -> Option<OpenOutcome> {
    let id = view.terminals.borrow().hosted_session_id(key);
    if let Some(id) = id {
        return Some(open_key(browser, view, id, Some(key)));
    }
    if super::promote_session_preview(view, key) {
        return Some(if view.message.is_none() {
            OpenOutcome::Opened
        } else {
            OpenOutcome::Failed
        });
    }
    None
}

pub struct JumpFailure {
    target: NavigationTarget,
    error: FocusError,
    retry: bool,
    pub(super) focus: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum JumpAction {
    Close,
    Retry,
    ViewHere,
}

impl JumpFailure {
    const CLOSE: modal::Button<JumpAction> = modal::Button {
        action: JumpAction::Close,
        label: "Close",
        enabled: true,
        primary: false,
    };
    const RETRY: modal::Button<JumpAction> = modal::Button {
        action: JumpAction::Retry,
        label: "Retry",
        enabled: true,
        primary: true,
    };
    const VIEW: modal::Button<JumpAction> = modal::Button {
        action: JumpAction::ViewHere,
        label: "View here",
        enabled: true,
        primary: false,
    };

    fn buttons(&self) -> &'static [modal::Button<JumpAction>] {
        if self.retry {
            &[Self::CLOSE, Self::RETRY, Self::VIEW]
        } else {
            &[
                Self::CLOSE,
                modal::Button {
                    primary: true,
                    ..Self::VIEW
                },
            ]
        }
    }

    pub(super) fn draw(&self, frame: &mut Frame<'_>) {
        let body = modal::shell(frame, "Could not move to session", 56, 7);
        frame.render_widget(Paragraph::new(format!("{}.", self.error)), body);
        if body.height > 1 {
            modal::buttons(
                frame,
                Rect::new(body.x, body.bottom() - 1, body.width, 1),
                self.buttons(),
                Some(self.focus),
            );
        }
    }
}

pub(super) fn handle_jump_failure(browser: &mut Browser, view: &mut View, key: KeyEvent) {
    let failure = view
        .session_jump_failure
        .as_mut()
        .expect("open move dialog");
    match key.code {
        KeyCode::Esc if key.kind == KeyEventKind::Press => view.session_jump_failure = None,
        KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right
            if key.kind == KeyEventKind::Press =>
        {
            let count = failure.buttons().len();
            let backward = matches!(key.code, KeyCode::BackTab | KeyCode::Left);
            failure.focus = (failure.focus + if backward { count - 1 } else { 1 }) % count;
        }
        _ => {
            let Some(action) = modal::activate(key, failure.buttons(), failure.focus) else {
                return;
            };
            let failure = view.session_jump_failure.take().expect("open move dialog");
            if action == JumpAction::Retry {
                open_target(browser, view, failure.target);
            } else if action == JumpAction::ViewHere {
                let opened = view
                    .terminals
                    .borrow_mut()
                    .open_existing(failure.target, true);
                match opened {
                    Ok(_) => open_local(browser, view),
                    Err(error) => {
                        open_error(view, error);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::inline_terminal::SessionLocation::{Elsewhere, Here, Unmarked};
    use crate::{domain::LaunchCommand, terminal_host::tests::with_test_views};
    use crossterm::event::Event;

    pub(in crate::tui) fn paired_session(
        test: impl FnOnce(&mut Browser, &mut View, &mut Manager, &LaunchCommand, u64, SessionKey),
    ) {
        with_test_views(|mut first, mut second, first_worker| {
            let mut browser = super::super::cleanup_tests::entry_fixture(1, 1);
            let session = browser.visible()[0].clone();
            let command = LaunchCommand {
                executable: "/bin/sleep".into(),
                args: vec!["60".into()],
                cwd: session.cwd.unwrap(),
                env: Vec::new(),
            };
            first
                .register_view(Some(PlatformRegistration::test_raw(1, "{}")))
                .unwrap();
            first
                .launch(&command, Some(session.key.clone()), session.title)
                .unwrap();
            let id = first.active.unwrap();
            first.publish_display(Some(id)).unwrap();
            second.register_view(None).unwrap();
            second.publish_display(None).unwrap();
            second.poll();
            let mut view = View::default();
            browser.set_hosted_sessions(second.hosted_sessions(&browser));
            *view.terminals.get_mut() = second;
            view.sync_terminal_folders(&mut browser);
            test(
                &mut browser,
                &mut view,
                &mut first,
                &command,
                id,
                session.key,
            );
            drop(first);
            first_worker.join().unwrap();
        });
    }

    #[test]
    fn finished_session_requires_its_visible_focused_terminal() {
        use super::super::{draw_pane, mouse::HitMap};
        use crate::{completion::Completions, domain::RuntimeStatus};

        paired_session(|browser, view, owner, _, _, key| {
            let mut turns = Completions::open(None).unwrap();
            browser.sources[0]
                .live
                .insert(key.clone(), RuntimeStatus::Running);
            turns.observe(browser.observed_statuses(), None).unwrap();
            browser.sources[0]
                .live
                .insert(key.clone(), RuntimeStatus::Idle);
            turns.observe(browser.observed_statuses(), None).unwrap();
            turns.refresh(&mut browser.unseen_completions).unwrap();
            assert_eq!(browser.runtime_status(&key), RuntimeStatus::Idle);

            view.drawer_open = true;
            let mut display =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 28)).unwrap();
            let picker = OpenSessionPicker {
                selected: Some(key.clone()),
                ..Default::default()
            };
            use crate::activity_animation::{LAVENDER, Palette, VIOLET};
            use ratatui::style::Color;
            use std::time::{Duration, Instant};
            for (background, base, halfway, peak) in [
                (
                    None,
                    LAVENDER,
                    Color::Rgb(200, 175, 255),
                    Color::Rgb(211, 190, 255),
                ),
                (
                    Some([240; 3]),
                    VIOLET,
                    Color::Rgb(94, 59, 145),
                    Color::Rgb(76, 48, 118),
                ),
            ] {
                view.terminal_background = background;
                for surface in ["Projects", "Sessions", "Activity", "Information"] {
                    let start = Instant::now();
                    let mut adjacent = None;
                    // Open the panel after the run ended, then keep it open for multiple cycles.
                    for (ms, enabled, expected) in [
                        (0, false, base),
                        (10, true, base),
                        (110, true, halfway),
                        (210, true, peak),
                        (410, true, base),
                        (1010, true, peak),
                    ] {
                        let now = start + Duration::from_millis(ms);
                        view.activity_animation
                            .set_palette(enabled.then_some(Palette { green: None }));
                        display
                            .draw(|frame| {
                                view.activity_animation
                                    .begin_frame(now, super::super::indicator_color(view));
                                match surface {
                                    "Activity" => {
                                        picker.draw(frame, browser, view, &mut HitMap::default())
                                    }
                                    "Information" => {
                                        let session = browser.session_record(&key).unwrap();
                                        super::super::session_information(browser, session)
                                            .draw_with_animation(
                                                frame,
                                                frame.area(),
                                                0,
                                                Some(&view.activity_animation),
                                            );
                                    }
                                    _ => draw_pane(
                                        frame,
                                        frame.area(),
                                        usize::from(surface == "Sessions"),
                                        browser,
                                        view,
                                    ),
                                }
                                assert_eq!(
                                    view.activity_animation.finish(frame, now).is_some(),
                                    enabled
                                );
                            })
                            .unwrap();
                        let cells = &display.backend().buffer().content;
                        let index = cells
                            .windows(8)
                            .position(|row| {
                                row.iter()
                                    .map(|c| c.symbol())
                                    .eq(["F", "i", "n", "i", "s", "h", "e", "d"])
                            })
                            .unwrap_or_else(|| panic!("missing Finished on {surface}"));
                        assert_eq!(cells[index - 2].symbol(), "✓");
                        assert_eq!(cells[index - 2].fg, expected);
                        let neighbors = [cells[index - 3].clone(), cells[index + 8].clone()];
                        assert_eq!(
                            adjacent.get_or_insert_with(|| neighbors.clone()),
                            &neighbors
                        );
                        assert!(
                            cells[index..index + 8]
                                .iter()
                                .all(|cell| cell.fg == expected),
                            "{surface} at {ms}"
                        );
                    }
                }
            }
            // The controlling view may still render its terminal behind the panel.
            std::mem::swap(view.terminals.get_mut(), owner);
            view.terminals.get_mut().visible = true;
            view.focus = 1;
            assert!(view.visible_conversation(browser, true).is_none());
            view.drawer_open = false;
            view.open_sessions = Some(picker);
            assert!(view.finished_prompt(browser).is_none());
            assert!(view.visible_conversation(browser, true).is_none());
            view.open_sessions = None;
            assert!(view.visible_conversation(browser, false).is_none());
            view.terminals.get_mut().visible = false;
            assert!(view.visible_conversation(browser, true).is_none());
            view.terminals.get_mut().visible = true;
            let visible = view.visible_conversation(browser, true);
            assert_eq!(visible.as_ref(), Some(&key));
            turns.refresh(&mut browser.unseen_completions).unwrap();
            let mut prompt = super::super::finished::Prompt::default();
            prompt.sync(view.finished_prompt(browser));
            assert_eq!(prompt.displayed, Some((key.clone(), 1)));
            use ratatui::style::Modifier;
            for (background, foreground, dim) in [
                (Some([255; 3]), Color::Rgb(219, 219, 219), false),
                (Some([0; 3]), Color::Rgb(35, 35, 35), false),
                (None, Color::DarkGray, true),
            ] {
                view.terminal_background = background;
                display
                    .draw(|frame| super::super::draw(frame, browser, view))
                    .unwrap();
                let buffer = display.backend().buffer();
                let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
                assert!(text.contains("✓ Finished"));
                assert!(text.contains("Esc Back to chat"));
                // The outer edge, including the terminal footer, must match other dialogs.
                let area = buffer.area;
                for (index, cell) in buffer.content.iter().enumerate() {
                    let (x, y) = buffer.pos_of(index);
                    if x == 0 || y == 0 || x + 1 == area.right() || y + 1 == area.bottom() {
                        assert_eq!((cell.fg, cell.bg), (foreground, Color::Reset), "at {x},{y}");
                        assert_eq!(cell.modifier.contains(Modifier::DIM), dim);
                    }
                }
                assert!(buffer.content.iter().any(|cell| {
                    cell.fg == Color::Cyan && !cell.modifier.contains(Modifier::DIM)
                }));
            }
            use crossterm::event::{Event, KeyModifiers, MouseEvent, MouseEventKind};
            let mut enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            for event in [
                Event::Paste("draft".into()),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    column: 0,
                    row: 0,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
            ] {
                assert!(prompt.consume(&event, true, &mut turns).unwrap());
            }
            assert!(
                prompt
                    .consume(&Event::Key(enter), false, &mut turns)
                    .unwrap()
            );
            turns.refresh(&mut browser.unseen_completions).unwrap();
            assert!(browser.unseen_completions.contains_key(&key));
            assert!(
                prompt
                    .consume(&Event::Key(enter), true, &mut turns)
                    .unwrap()
            );
            prompt.sync(None);
            for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
                enter.kind = kind;
                assert!(
                    prompt
                        .consume(&Event::Key(enter), true, &mut turns)
                        .unwrap()
                );
            }
            enter.kind = KeyEventKind::Press;
            assert!(
                !prompt
                    .consume(&Event::Key(enter), true, &mut turns)
                    .unwrap()
            );
            turns.refresh(&mut browser.unseen_completions).unwrap();
            assert_eq!(
                browser
                    .display_status(&key, browser.runtime_status(&key))
                    .label(),
                Some("Idle")
            );
            display
                .draw(|frame| super::super::draw(frame, browser, view))
                .unwrap();
            let restored = &display.backend().buffer()[(0, 0)];
            assert!(!restored.modifier.contains(Modifier::DIM));
            assert_ne!(restored.fg, Color::DarkGray);
            std::mem::swap(view.terminals.get_mut(), owner);
        });
    }

    #[tokio::test]
    async fn session_row_indicator_follows_the_open_destination_on_refresh() {
        let (_, history) = crate::git_sessions::tests::fixture().await;
        paired_session(|browser, view, owner, _, id, key| {
            view.history = history;
            view.drawer_open = true;
            let mut columns = std::collections::BTreeMap::new();
            let mut assert_row = |view: &View, slot: &str| {
                use ratatui::style::Color;
                let color = match view.terminal_background {
                    Some([255, 255, 255]) => Color::Rgb(112, 70, 173),
                    _ => Color::Rgb(190, 160, 255),
                };
                let marked = slot != "  ";
                let mut display =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(88, 24)).unwrap();
                let session = browser.saved_session(&key).unwrap();
                let mut hits = super::super::mouse::HitMap::default();
                for surface in ["Projects", "Sessions", "Search", "Activity"] {
                    display
                        .draw(|frame| match surface {
                            "Projects" => {
                                super::super::draw_pane(frame, frame.area(), 0, browser, view)
                            }
                            "Sessions" => {
                                super::super::draw_pane(frame, frame.area(), 1, browser, view)
                            }
                            "Search" => super::super::draw_search_body(
                                frame,
                                frame.area(),
                                browser,
                                view,
                                &mut hits,
                                false,
                            ),
                            _ => OpenSessionPicker::default().draw(frame, browser, view, &mut hits),
                        })
                        .unwrap();
                    let cells = display
                        .backend()
                        .buffer()
                        .content
                        .chunks(88)
                        .find(|cells| {
                            cells
                                .iter()
                                .map(|c| c.symbol())
                                .collect::<String>()
                                .contains(&session.title)
                        })
                        .unwrap_or_else(|| panic!("missing session on {surface}"));
                    let line: String = cells.iter().map(|c| c.symbol()).collect();
                    let title = line.find(&session.title).unwrap();
                    let info = if matches!(surface, "Projects" | "Activity") {
                        let before_status = line[..title].strip_suffix(" · ").unwrap();
                        before_status.rfind(' ').unwrap() - 1
                    } else {
                        title
                    };
                    assert!(line[..info].ends_with(slot), "{surface}: {line}");
                    let x = unicode_width::UnicodeWidthStr::width(&line[..info]);
                    if let Some(previous) = columns.insert(surface, x) {
                        assert_eq!(x, previous, "{surface}: {line}");
                    }
                    assert_eq!(cells[x - 2].fg == color, marked, "{surface}: {line}");
                    assert_ne!(cells[x - 1].fg, color);
                    assert_ne!(cells[x].fg, color);
                    if surface == "Activity" {
                        assert_eq!(cells[x - 2].bg, cells[x].bg);
                        assert!(
                            cells[x - 2]
                                .modifier
                                .contains(ratatui::style::Modifier::BOLD)
                        );
                    }
                }
                let annotation = crate::git_sessions::Annotation {
                    display: browser
                        .display_status(&session.key, crate::domain::RuntimeStatus::Idle),
                    session,
                    status: crate::domain::RuntimeStatus::Idle,
                    oid: "commit".into(),
                    root: "/tmp".into(),
                    label: None,
                    branch: None,
                    family: crate::subagents::Row {
                        depth: 1,
                        ..Default::default()
                    },
                };
                let line = ratatui::text::Line::from(super::super::git_session_spans(
                    browser,
                    view,
                    (0, None),
                    &annotation,
                    "└─ ",
                    false,
                    80,
                ));
                assert!(
                    line.to_string()
                        .contains(&format!("└─ {slot}○ Idle · {}", annotation.session.title))
                );
                assert_eq!(
                    line.spans
                        .iter()
                        .any(|span| span.content == slot.trim_end() && span.style.fg == Some(color)),
                    marked
                );
            };
            owner.visible = true;
            assert_eq!(owner.session_location(&key), Here);
            for background in [None, Some([24; 3]), Some([255; 3])] {
                view.terminal_background = background;
                assert_row(view, "↪ ");
            }
            for (displayed, registered, expected) in [
                (None, true, false),
                (Some(id), false, false),
                (Some(id), true, true),
            ] {
                owner
                    .register_view(registered.then(|| PlatformRegistration::test_raw(1, "{}")))
                    .unwrap();
                owner.publish_display(displayed).unwrap();
                let manager = view.terminals.get_mut();
                manager.wake_display_poll();
                let (changed, _) = manager.poll();
                assert_eq!(
                    manager.session_location(&key),
                    if expected { Elsewhere } else { Unmarked }
                );
                if displayed.is_none() || expected {
                    assert!(changed);
                }
                assert_row(view, if expected { "↪ " } else { "  " });
            }

            let spectator = view.terminals.get_mut();
            spectator
                .spectate(NavigationTarget::new(id, Some(&key)))
                .unwrap();
            spectator.visible = true;
            assert_row(view, "↪ ");

            // Without a platform registration, ordinary activation takes control here.
            owner.register_view(None).unwrap();
            let other = view.terminals.get_mut();
            other
                .register_view(Some(PlatformRegistration::test_raw(1, "{}")))
                .unwrap();
            assert!(
                other
                    .open_existing(NavigationTarget::new(id, Some(&key)), false)
                    .unwrap()
                    .is_none()
            );
            other.publish_display(Some(id)).unwrap();
            other.wake_display_poll();
            other.poll();
            owner.wake_display_poll();
            owner.poll();
            assert_eq!(owner.session_location(&key), Elsewhere);
            other.visible = true;
            assert_eq!(other.session_location(&key), Here);
            assert_eq!(
                owner.session_location(&SessionKey {
                    native_id: "saved-only".into(),
                    ..key.clone()
                }),
                Unmarked
            );
            for background in [Some([24; 3]), Some([255; 3])] {
                view.terminal_background = background;
                assert_row(view, "▣ ");
            }
            view.terminals.get_mut().visible = false;
            assert_row(view, "  ");
        });
    }

    #[test]
    fn sessions_hide_archived_conversations_with_open_terminals() {
        paired_session(|browser, view, _, _, _, key| {
            view.show_workspace_tab(1);
            browser.mark_session_archived(&key);
            let rows = super::super::search_rows(browser, view);
            assert!(!rows.iter().any(|s| s.key == key));
            assert!(super::super::workspace_terminals(browser, view, &rows).is_empty());
            browser.include_archived = true;
            let rows = super::super::search_rows(browser, view);
            assert!(rows.iter().any(|s| s.key == key));
            assert!(super::super::workspace_terminals(browser, view, &rows).is_empty());
        });
    }

    #[test]
    fn raw_terminal_row_indicator_follows_its_exact_terminal() {
        paired_session(|browser, view, owner, command, session_id, _| {
            let title = "Unattached terminal";
            owner.launch(command, None, title.into()).unwrap();
            let raw_id = owner.active.unwrap();
            view.selected_session_terminal = Some(raw_id);
            view.terminal_background = Some([255; 3]);
            let mut columns = std::collections::BTreeMap::new();
            for (displayed, local, selected, glyph) in [
                (raw_id, false, true, "↪"),
                (session_id, false, true, " "),
                (raw_id, true, true, "▣"),
                (raw_id, true, false, "▣"),
                (session_id, true, true, " "),
            ] {
                if local {
                    owner.publish_display(None).unwrap();
                    let manager = view.terminals.get_mut();
                    assert!(
                        manager
                            .open_existing(NavigationTarget::new(displayed, None), false)
                            .unwrap()
                            .is_none()
                    );
                    manager.visible = true;
                    manager.publish_display(Some(displayed)).unwrap();
                } else {
                    owner.publish_display(Some(displayed)).unwrap();
                }
                view.selected_session_terminal = selected.then_some(raw_id);
                view.terminals.get_mut().wake_display_poll();
                view.terminals.get_mut().poll();
                for surface in ["Sessions", "Search"] {
                    view.show_workspace_tab(usize::from(surface == "Search"));
                    view.search_control = 4;
                    let mut display =
                        ratatui::Terminal::new(ratatui::backend::TestBackend::new(88, 24)).unwrap();
                    display
                        .draw(|frame| {
                            if surface == "Sessions" {
                                super::super::draw_pane(frame, frame.area(), 1, browser, view);
                            } else {
                                super::super::draw_workspace_sessions(
                                    frame,
                                    frame.area(),
                                    browser,
                                    view,
                                    &mut Default::default(),
                                );
                            }
                        })
                        .unwrap();
                    let buffer = display.backend().buffer();
                    let cells = buffer
                        .content
                        .chunks(88)
                        .find(|cells| {
                            cells
                                .iter()
                                .map(|c| c.symbol())
                                .collect::<String>()
                                .contains(title)
                        })
                        .unwrap_or_else(|| panic!("missing raw terminal in {surface}"));
                    let line: String = cells.iter().map(|c| c.symbol()).collect();
                    let prefix = line.split_once(title).unwrap().0;
                    let prefix = if surface == "Search" {
                        prefix.strip_suffix("  open · ").unwrap()
                    } else {
                        prefix
                    };
                    let marked = glyph != " ";
                    let selection = if selected { "> " } else { "  " };
                    assert!(
                        prefix.ends_with(&format!("{selection}{glyph} ")),
                        "{surface}: {line}"
                    );
                    let x = unicode_width::UnicodeWidthStr::width(prefix);
                    if let Some(previous) = columns.insert(surface, x) {
                        assert_eq!(x, previous);
                    }
                    let purple = ratatui::style::Color::Rgb(112, 70, 173);
                    assert_eq!(cells[x - 2].fg == purple, marked);
                    assert_ne!(cells[x - 1].fg, purple);
                    assert_ne!(cells[x].fg, purple);
                    assert_eq!(cells[x - 2].bg, cells[x].bg);
                }
            }
        });
    }

    #[test]
    fn platform_registration_retries_transient_discovery_on_idle_redraw() {
        paired_session(|_, view, owner, _, id, _| {
            owner.register_view(None).unwrap();
            let other = view.terminals.get_mut();
            let lookup = |manager: &Manager| match manager.destination(id).unwrap() {
                DestinationLookup::Elsewhere(destination) => destination,
                result => panic!("expected the existing controller, got {result:?}"),
            };
            let previous = lookup(other);
            assert!(previous.platform.is_none());

            let mut discovery = PlatformDiscovery::default();
            let now = Instant::now();
            discovery
                .register_with(owner, false, || now, || unreachable!())
                .unwrap();
            assert_eq!(discovery.retry_deadline(), None);
            discovery
                .register_with(owner, true, || now, || Err(FocusError::Stale))
                .unwrap();
            let retry_at = discovery.retry_deadline().unwrap();
            discovery
                .register_with(owner, true, || now, || unreachable!())
                .unwrap();
            discovery
                .register_with(owner, true, || retry_at, || Err(FocusError::Platform))
                .unwrap();
            let next_retry_at = discovery.retry_deadline().unwrap();
            assert!(next_retry_at > retry_at);
            discovery
                .register_with(
                    owner,
                    true,
                    || next_retry_at,
                    || Ok(PlatformRegistration::test_raw(1, "{}")),
                )
                .unwrap();
            assert_eq!(discovery.retry_deadline(), None);
            discovery
                .register_with(owner, true, || next_retry_at, || unreachable!())
                .unwrap();

            let registered = lookup(other);
            assert_eq!(
                registered.platform,
                Some(PlatformRegistration::test_raw(1, "{}"))
            );
            assert_eq!(registered.view, previous.view);
            assert_eq!(registered.terminal, previous.terminal);
            assert_eq!(registered.key, previous.key);
            assert_eq!(owner.destination(id).unwrap(), DestinationLookup::Here);
            assert!(other.revalidate_destination(registered).unwrap());
            assert!(!other.revalidate_destination(previous).unwrap());
        });
    }

    #[test]
    fn platform_registration_pauses_without_a_display_and_stops_after_bounded_retries() {
        let mut manager = Manager::default();
        let mut discovery = PlatformDiscovery::default();
        let mut now = Instant::now();
        discovery
            .register_with(&mut manager, true, || now, || Err(FocusError::Platform))
            .unwrap();
        now = discovery.retry_deadline().unwrap();
        discovery
            .register_with(&mut manager, false, || now, || unreachable!())
            .unwrap();
        assert_eq!(discovery.retry_deadline(), None);

        for attempt in 2..=PLATFORM_DISCOVERY_ATTEMPTS {
            discovery
                .register_with(&mut manager, true, || now, || Err(FocusError::Stale))
                .unwrap();
            if attempt < PLATFORM_DISCOVERY_ATTEMPTS {
                now = discovery.retry_deadline().unwrap();
            }
        }
        assert_eq!(discovery.retry_deadline(), None);
        discovery
            .register_with(&mut manager, true, || now, || unreachable!())
            .unwrap();
    }

    #[test]
    fn platform_registration_does_not_retry_permanent_failures() {
        let mut manager = Manager::default();
        let now = Instant::now();
        for error in [FocusError::Unsupported, FocusError::Ambiguous] {
            let mut discovery = PlatformDiscovery::default();
            discovery
                .register_with(&mut manager, true, || now, || Err(error))
                .unwrap();
            assert_eq!(discovery.retry_deadline(), None);
            discovery
                .register_with(&mut manager, true, || now, || unreachable!())
                .unwrap();
        }
    }

    #[test]
    fn manual_switch_uses_the_alternate_focus_adapter() {
        use std::{cell::RefCell, rc::Rc};

        use crate::session_focus::test_adapter;

        for error in [None, Some(FocusError::Stale), Some(FocusError::Platform)] {
            paired_session(|browser, view, owner, _, id, key| {
                let owner = Rc::new(RefCell::new(std::mem::take(owner)));
                let route = |switch: &mut dyn FnMut()| {
                    let registration = if error == Some(FocusError::Platform) {
                        test_adapter::failing_registration()
                    } else {
                        test_adapter::ready_registration()
                    };
                    owner
                        .borrow_mut()
                        .register_view(Some(registration))
                        .unwrap();
                    let owner = Rc::clone(&owner);
                    test_adapter::with_before_focus(
                        move || {
                            if error == Some(FocusError::Stale) {
                                // Change the registered view after selection, while the
                                // same owner still controls the same terminal.
                                owner
                                    .borrow_mut()
                                    .register_view(Some(test_adapter::failing_registration()))
                                    .unwrap();
                            }
                        },
                        switch,
                    );
                };

                route(&mut || {
                    let result = open_key(browser, view, id, Some(&key));
                    assert!(
                        result
                            == if error.is_some() {
                                OpenOutcome::Failed
                            } else {
                                OpenOutcome::Jumped
                            }
                    );
                });
                assert_eq!(
                    view.session_jump_failure
                        .as_ref()
                        .map(|failure| failure.error),
                    error
                );
                assert_eq!(view.terminals.borrow().active, None);
                assert_eq!(
                    owner.borrow().destination(id).unwrap(),
                    DestinationLookup::Here
                );

                if error.is_some() {
                    handle_jump_failure(browser, view, KeyCode::Tab.into());
                    handle_jump_failure(browser, view, KeyCode::Enter.into());
                    assert_eq!(view.terminals.borrow().active, Some(id));
                    assert_eq!(
                        owner.borrow().destination(id).unwrap(),
                        DestinationLookup::Here
                    );
                }
            });
        }
    }

    #[test]
    fn retired_attention_shortcuts_preserve_the_switcher_and_remote_controller() {
        use crossterm::event::{KeyEvent, KeyModifiers};

        paired_session(|browser, view, owner, _, id, key| {
            owner
                .register_view(Some(
                    crate::session_focus::test_adapter::ready_registration(),
                ))
                .unwrap();
            view.open_sessions = Some(OpenSessionPicker {
                selected: Some(key.clone()),
                ..Default::default()
            });
            let remote = view.terminals.borrow().destination(id).unwrap();
            assert!(matches!(remote, DestinationLookup::Elsewhere(_)));
            for (code, modifiers) in [
                (KeyCode::Char('g'), KeyModifiers::ALT),
                (KeyCode::F(7), KeyModifiers::NONE),
            ] {
                assert!(matches!(
                    super::super::handle_key(browser, view, KeyEvent::new(code, modifiers)),
                    Action::Continue
                ));
                assert!(view.session_jump_failure.is_none());
                assert_eq!(view.terminals.borrow().active, None);
                assert_eq!(view.terminals.borrow().destination(id).unwrap(), remote);
                assert_eq!(
                    view.open_sessions.as_ref().unwrap().selected.as_ref(),
                    Some(&key)
                );
            }
        });
    }

    #[test]
    fn session_navigation_keeps_source_state_on_jump_and_races() {
        paired_session(|browser, view, first, command, id, key| {
            view.editing = true;
            view.search_query = "Session".into();
            view.search_selected = Some(key.clone());
            let original = browser.selected.clone();
            let unmatched = "does not match";
            browser.query = unmatched.into();
            assert!(
                open_with_focus(
                    browser,
                    view,
                    NavigationTarget::new(id, Some(&key)),
                    |terminals, destination| {
                        assert_eq!(destination.terminal, id);
                        assert!(
                            terminals
                                .revalidate_destination(destination.clone())
                                .unwrap()
                        );
                        Ok(())
                    }
                ) == OpenOutcome::Jumped
            );
            assert_eq!(view.terminals.borrow().active, None);
            assert!(view.editing);
            assert_eq!(browser.selected, original);
            assert_eq!(browser.query, unmatched);
            assert_eq!(view.search_selected, Some(key.clone()));

            // Model the shared host discovering another launch while resume was in flight.
            assert!(
                launch(
                    browser,
                    view,
                    command,
                    Some(key.clone()),
                    "Concurrent".into(),
                    false
                )
                .unwrap()
                    == OpenOutcome::Failed
            );
            assert!(view.session_jump_failure.is_some());
            assert_eq!(view.terminals.borrow().active, None);
            assert!(view.editing);
            assert_eq!(browser.selected, original);
            assert_eq!(first.destination(id).unwrap(), DestinationLookup::Here);
        });
    }

    #[test]
    fn session_navigation_spectate_and_failed_jump_do_not_claim_control() {
        paired_session(|browser, view, first, _, id, key| {
            assert_eq!(
                menu_entries(browser, view)
                    .iter()
                    .map(|row| row.label)
                    .collect::<Vec<_>>(),
                ["Move to", "Swap Here", "Spectate here"]
            );
            view.open_sessions = Some(OpenSessionPicker {
                selected: Some(key.clone()),
                ..Default::default()
            });
            let keypress = |view: &mut View, browser: &mut Browser, code: KeyCode| {
                super::super::handle_mapped_key(browser, view, code.into())
            };
            assert_eq!(
                keypress(view, browser, KeyCode::Char('?')),
                Action::Continue
            );
            assert!(view.help);
            assert_eq!(keypress(view, browser, KeyCode::Enter), Action::Continue);
            assert!(!view.help);
            assert!(view.open_sessions.is_some());
            assert!(view.session_jump_failure.is_some());
            assert_eq!(keypress(view, browser, KeyCode::Esc), Action::Continue);
            view.open_sessions = None;
            spectate(browser, view, NavigationTarget::new(id, None));
            assert_eq!(view.terminals.borrow().active, Some(id));
            let enter = KeyEvent::from(KeyCode::Enter);
            view.terminals
                .borrow_mut()
                .input(&Event::Key(enter))
                .unwrap();
            assert_eq!(first.destination(id).unwrap(), DestinationLookup::Here);

            view.terminals.borrow_mut().background();
            super::super::seed_workspace(browser, view);
            view.show_workspace_tab(1);
            view.search_control = 4;
            assert_eq!(
                super::super::handle_mapped_key(browser, view, enter),
                Action::Continue
            );
            assert!(
                view.session_jump_failure.is_some(),
                "Sessions uses shared navigation"
            );
            assert!(view.drawer_open);
            handle_jump_failure(browser, view, KeyCode::Tab.into());
            handle_jump_failure(browser, view, enter);
            view.terminals
                .borrow_mut()
                .input(&Event::Key(enter))
                .unwrap();
            assert_eq!(first.destination(id).unwrap(), DestinationLookup::Here);

            view.terminals.borrow_mut().background();
            assert!(open_key(browser, view, id, Some(&key)) == OpenOutcome::Failed);
            first.publish_display(None).unwrap();
            handle_jump_failure(browser, view, KeyCode::Tab.into());
            handle_jump_failure(browser, view, enter);
            let terminals = view.terminals.borrow();
            assert_eq!(terminals.active, Some(id));
            assert!(
                terminals
                    .open_terminals()
                    .find(|terminal| terminal.id == id)
                    .unwrap()
                    .writable()
            );
        });
    }

    #[test]
    fn swap_here_receives_into_an_empty_view_and_returns_the_other_to_history() {
        paired_session(|browser, view, first, _, id, key| {
            view.open_sessions = Some(OpenSessionPicker {
                selected: Some(key),
                ..Default::default()
            });
            super::super::open_help(browser, view);
            view.help_query = "swap here".into();
            super::super::handle_mapped_key(browser, view, KeyCode::Enter.into());
            assert!(!view.help);
            view.terminals.get_mut().poll();
            let swap = view.terminals.get_mut().take_swap().unwrap();
            apply_swap(browser, view, *swap);
            assert!(view.open_sessions.is_none());
            assert_eq!(view.terminals.get_mut().active, Some(id));
            assert!(
                view.terminals
                    .get_mut()
                    .publish_view(Some(id), None, None)
                    .unwrap()
            );

            first.wake_display_poll();
            first.poll();
            let swap = first.take_swap().unwrap();
            assert_eq!(first.active, None);
            assert_eq!(swap.outgoing, Some(id));
            first.sync_folder(Some(std::path::Path::new("/tmp")));
            assert_eq!(first.active, None);
            first.publish_display(None).unwrap();
            assert!(matches!(
                first.destination(id).unwrap(),
                DestinationLookup::Elsewhere(_)
            ));
        });
    }

    #[cfg(unix)]
    #[test]
    fn swap_here_exchanges_pty_output_and_routes_only_the_reviewed_stop() {
        use std::{
            os::unix::ffi::OsStringExt,
            path::PathBuf,
            time::{Duration, Instant},
        };

        with_test_views(|mut first, mut second, first_worker| {
            let mut browser = super::super::cleanup_tests::entry_fixture(2, 1);
            let sessions = browser.visible();
            let launch = |manager: &mut Manager,
                          label: &str,
                          session: &crate::domain::SessionSummary| {
                manager
                    .register_view(Some(PlatformRegistration::test_raw(1, "{}")))
                    .unwrap();
                manager.area = Rect::new(0, 0, 80, 10);
                manager.launch(
                    &LaunchCommand {
                        executable: "/bin/sh".into(),
                        args: vec!["-c".into(),
                            r#"for i in $(seq 1 25); do printf '%s-history-%s\n' "$0" "$i"; done; echo "$0-live"; while IFS= read -r line; do echo "$0:$line"; done"#.into(),
                            label.into()],
                        cwd: session.cwd.clone().unwrap(),
                        env: Vec::new(),
                    },
                    Some(session.key.clone()),
                    session.title.clone(),
                ).unwrap();
                manager.active.unwrap()
            };
            let first_key = sessions[0].key.clone();
            let a = launch(&mut first, "alpha", &sessions[0]);
            let b = launch(&mut second, "beta", &sessions[1]);
            let target = crate::worktree_discard::SessionTarget {
                source: crate::folder_move::Source {
                    binary: "/fixture/exact-codex".into(),
                    home: PathBuf::from(std::ffi::OsString::from_vec(
                        b"/fixture/home-\xff".to_vec(),
                    )),
                    id: sessions[1].key.source_id.clone(),
                },
                session: sessions[1].clone(),
            };
            let stop_key = target.session.key.clone();
            let home = target.source.home.clone();
            let mut stop =
                crate::session_release_ui::Modal::new("/fixture/state".into(), vec![target], false);
            stop.focus_button(1);
            first.publish_display(Some(a)).unwrap();
            second
                .publish_view(Some(b), stop.stop_confirmation(&stop_key), None)
                .unwrap();
            first.wake_display_poll();
            first.poll();
            browser.set_hosted_sessions(first.hosted_sessions(&browser));
            // A previously cached spectator must gain input after the swap.
            first
                .spectate(NavigationTarget::new(b, Some(&stop_key)))
                .unwrap();
            assert!(first.session_history().is_empty());
            assert!(
                first
                    .open_existing(NavigationTarget::new(a, None), false)
                    .unwrap()
                    .is_none()
            );

            let mut requester = View::default();
            *requester.terminals.get_mut() = first;
            let mut receiver = View {
                session_release: Some(stop),
                ..Default::default()
            };
            *receiver.terminals.get_mut() = second;
            requester.open_sessions = Some(OpenSessionPicker {
                selected: Some(stop_key.clone()),
                ..Default::default()
            });
            let mut display =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
            display
                .draw(|frame| super::super::draw(frame, &browser, &requester))
                .unwrap();
            assert_eq!(manager_display(&requester), Some(a));
            display
                .draw(|frame| super::super::draw(frame, &browser, &receiver))
                .unwrap();
            assert_eq!(manager_display(&receiver), Some(b));
            assert_eq!(
                displayed_stop(&receiver, Some(b)).unwrap().session.key,
                stop_key
            );
            super::super::open_help(&browser, &mut requester);
            requester.help_query = "swap here".into();
            assert_eq!(
                super::super::handle_mapped_key(
                    &mut browser,
                    &mut requester,
                    KeyCode::Enter.into()
                ),
                Action::Continue
            );
            assert!(!consume_stop_confirmation(&mut receiver));

            let mut receiver_browser = super::super::cleanup_tests::entry_fixture(2, 1);
            for (view, browser, id) in [
                (&mut requester, &mut browser, b),
                (&mut receiver, &mut receiver_browser, a),
            ] {
                view.terminals.get_mut().wake_display_poll();
                view.terminals.get_mut().poll();
                let swap = view.terminals.get_mut().take_swap().unwrap();
                apply_swap(browser, view, *swap);
                assert_eq!(view.terminals.get_mut().active, Some(id));
                let stop = displayed_stop(view, Some(id));
                assert!(
                    view.terminals
                        .get_mut()
                        .publish_view(Some(id), stop, None)
                        .unwrap()
                );
            }
            assert!(requester.open_sessions.is_none());
            assert!(receiver.session_release.is_none());
            assert_eq!(
                requester.terminals.borrow().session_history(),
                [stop_key.clone(), first_key.clone()]
            );
            assert_eq!(
                receiver.terminals.borrow().session_history(),
                [first_key, stop_key.clone()]
            );
            let chosen = requester
                .session_release
                .as_ref()
                .unwrap()
                .pending_target()
                .unwrap();
            assert_eq!(chosen.session.key, stop_key);
            assert_eq!(chosen.source.home, home);

            // Drive both original PTYs after the exchange and check rendered output.
            fn output(
                view: &mut View,
                display: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
            ) -> String {
                view.terminals.get_mut().wake_display_poll();
                view.terminals.get_mut().poll();
                display
                    .draw(|frame| {
                        view.terminals
                            .get_mut()
                            .draw(frame, frame.area(), true, false);
                    })
                    .unwrap();
                display
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect()
            }
            for (view, label) in [(&mut requester, "beta"), (&mut receiver, "alpha")] {
                let deadline = Instant::now() + Duration::from_secs(3);
                while !output(view, &mut display).contains(&format!("{label}-live")) {
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(10));
                }
                for _ in 0..10 {
                    view.terminals
                        .get_mut()
                        .mouse(crossterm::event::MouseEvent {
                            kind: crossterm::event::MouseEventKind::ScrollUp,
                            column: 3,
                            row: 4,
                            modifiers: crossterm::event::KeyModifiers::NONE,
                        })
                        .unwrap();
                }
                assert!(output(view, &mut display).contains(&format!("{label}-history-1 ")));
                for key in [KeyCode::Char('x'), KeyCode::Enter] {
                    view.terminals
                        .get_mut()
                        .input(&Event::Key(key.into()))
                        .unwrap();
                }
                while !output(view, &mut display).contains(&format!("{label}:x")) {
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(10));
                }
            }

            assert_eq!(
                super::super::handle_mapped_key(
                    &mut browser,
                    &mut requester,
                    KeyCode::Enter.into()
                ),
                Action::ApplySessionRelease
            );
            assert!(consume_stop_confirmation(&mut requester));
            let manager = requester.terminals.get_mut();
            let mut reviewed = manager.session_terminals(&stop_key);
            assert_eq!(reviewed[0].id, b);
            reviewed[0].id = a;
            assert!(
                manager
                    .close_session_terminals(&stop_key, &reviewed)
                    .is_err()
            );
            let reviewed = manager.session_terminals(&stop_key);
            assert!(
                manager
                    .close_session_terminals(&stop_key, &reviewed)
                    .is_ok()
            );
            manager.wake_display_poll();
            manager.poll();
            assert!(
                manager
                    .open_terminals()
                    .any(|terminal| terminal.id == a && !terminal.is_closing())
            );
            assert!(
                !manager
                    .open_terminals()
                    .any(|terminal| terminal.id == b && !terminal.is_closing())
            );
            drop(requester);
            first_worker.join().unwrap();
        });
    }

    #[test]
    fn session_navigation_registers_the_drawn_terminal_under_the_picker() {
        paired_session(|browser, view, _, _, id, _| {
            spectate(browser, view, NavigationTarget::new(id, None));
            view.open_sessions = Some(OpenSessionPicker::default());
            let mut display =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
            display
                .draw(|frame| super::super::draw(frame, browser, view))
                .unwrap();
            assert_eq!(manager_display(view), Some(id));

            view.open_sessions = None;
            view.toggle_drawer();
            view.focus = 0;
            display.resize(Rect::new(0, 0, 50, 12)).unwrap();
            display.backend_mut().resize(50, 12);
            display
                .draw(|frame| super::super::draw(frame, browser, view))
                .unwrap();
            assert_eq!(view.terminals.borrow().active, Some(id));
            assert_eq!(manager_display(view), Some(id));
        });
    }
}
