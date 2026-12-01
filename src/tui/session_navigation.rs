use std::{
    io,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{Frame, layout::Rect, widgets::Paragraph};

use super::{Action, Browser, Command, MenuEntry, OpenSessionPicker, View, attention};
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
    ) -> io::Result<()> {
        self.register_with(
            terminals,
            displayed,
            Instant::now,
            session_focus::discover_current,
        )
    }

    fn register_with(
        &mut self,
        terminals: &mut Manager,
        displayed: Option<u64>,
        clock: impl Fn() -> Instant,
        discover: impl FnOnce() -> Result<PlatformRegistration, FocusError>,
    ) -> io::Result<()> {
        if displayed.is_none() {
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

/// Shared by manual and Attention navigation. The caller may supply an additional
/// check for the specific attention item it is acting on.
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
        let rows = OpenSessionPicker::rows(browser);
        rows.get(picker.selection(&rows))
            .and_then(|row| terminals.hosted_session_id(&row.session.key))
    } else {
        match view.context() {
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
        _ if view.open_sessions.is_some() => "Sessions",
        0 => "Folders",
        1 => "Sessions",
        _ => "Git",
    };
    let source = terminals.swap_source(manager_display_with(&terminals, view));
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

pub(super) fn open_local(browser: &mut Browser, view: &mut View, id: u64, previous: Option<u64>) {
    view.open_sessions = None;
    view.worktree_picker = None;
    view.editing = false;
    if previous != Some(id) && view.attention.reviewing() {
        attention::exit(view);
    }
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
    let previous = view.terminals.borrow().active;
    if !view.terminals.borrow().is_hosted() {
        super::open_terminal(view, id);
        if view.message.is_some() {
            return OpenOutcome::Failed;
        }
        open_local(browser, view, id, previous);
        return OpenOutcome::Opened;
    }

    let attachment = view.terminals.borrow_mut().open_existing(target, false);
    match attachment {
        Ok(None) => {
            open_local(browser, view, id, previous);
            OpenOutcome::Opened
        }
        Ok(Some(destination)) => match focus(&view.terminals.borrow(), &destination) {
            Ok(()) => OpenOutcome::Jumped,
            Err(error) => {
                view.session_jump_failure = Some(JumpFailure {
                    target: destination.navigation_target(),
                    error,
                    focus: 0,
                });
                OpenOutcome::Failed
            }
        },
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
    let id = target.id;
    let previous = view.terminals.borrow().active;
    let result = view.terminals.borrow_mut().spectate(target);
    match result {
        Ok(()) => open_local(browser, view, id, previous),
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
    manager_display_with(&view.terminals.borrow(), view)
}

fn manager_display_with(terminals: &Manager, view: &View) -> Option<u64> {
    // The owned manager is also used for Git previews and remembers folder views
    // even when its panel is hidden. A focused Attention review can replace the
    // terminal cells while the view continues to display the same session.
    if terminals.visible {
        terminals.active
    } else {
        attention::displayed_review(view).filter(|id| terminals.active == Some(*id))
    }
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
    if view.attention.reviewing() {
        attention::detach_review(view);
    }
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
    if let Some(id) = active {
        open_local(browser, view, id, swap.outgoing);
    } else {
        view.open_sessions = None;
        view.worktree_picker = None;
        view.editing = false;
        super::show_terminal(view);
    }
    if let Some(review) = swap.review {
        attention::restore_review(browser, view, review);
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
    preview: bool,
) -> Option<OpenOutcome> {
    let id = view.terminals.borrow().hosted_session_id(key);
    if let Some(id) = id {
        if preview {
            super::open_session_terminal(browser, view, id);
            return Some(if view.message.is_none() {
                OpenOutcome::Opened
            } else {
                OpenOutcome::Failed
            });
        }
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

pub(super) fn finish_resume_preview(browser: &Browser, view: &mut View, key: &SessionKey) {
    if let Some(owner) = view.checkout_preview_owner(browser)
        && owner.key.as_ref() == Some(key)
    {
        attention::open_preview(view, owner);
    }
}

pub struct JumpFailure {
    target: NavigationTarget,
    error: FocusError,
    pub(super) focus: usize,
}

impl JumpFailure {
    const BUTTONS: [modal::Button<bool>; 2] = [
        modal::Button {
            action: false,
            label: "Close",
            enabled: true,
            primary: false,
        },
        modal::Button {
            action: true,
            label: "View here",
            enabled: true,
            primary: true,
        },
    ];

    pub(super) fn draw(&self, frame: &mut Frame<'_>) {
        let body = modal::shell(frame, "Could not move to session", 56, 7);
        frame.render_widget(Paragraph::new(format!("{}.", self.error)), body);
        if body.height > 1 {
            modal::buttons(
                frame,
                Rect::new(body.x, body.bottom() - 1, body.width, 1),
                &Self::BUTTONS,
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
            failure.focus = 1 - failure.focus
        }
        _ => {
            let Some(view_here) = modal::activate(key, &JumpFailure::BUTTONS, failure.focus) else {
                return;
            };
            let failure = view.session_jump_failure.take().expect("open move dialog");
            if view_here {
                let id = failure.target.id;
                let previous = view.terminals.borrow().active;
                let opened = view
                    .terminals
                    .borrow_mut()
                    .open_existing(failure.target, true);
                match opened {
                    Ok(_) => open_local(browser, view, id, previous),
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
    use crate::{domain::LaunchCommand, terminal_host::tests::with_test_views};
    use crossterm::event::{Event, KeyModifiers};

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
                .register_with(owner, None, || now, || unreachable!())
                .unwrap();
            assert_eq!(discovery.retry_deadline(), None);
            discovery
                .register_with(owner, Some(id), || now, || Err(FocusError::Stale))
                .unwrap();
            let retry_at = discovery.retry_deadline().unwrap();
            discovery
                .register_with(owner, Some(id), || now, || unreachable!())
                .unwrap();
            discovery
                .register_with(owner, Some(id), || retry_at, || Err(FocusError::Platform))
                .unwrap();
            let next_retry_at = discovery.retry_deadline().unwrap();
            assert!(next_retry_at > retry_at);
            discovery
                .register_with(
                    owner,
                    Some(id),
                    || next_retry_at,
                    || Ok(PlatformRegistration::test_raw(1, "{}")),
                )
                .unwrap();
            assert_eq!(discovery.retry_deadline(), None);
            discovery
                .register_with(owner, Some(id), || next_retry_at, || unreachable!())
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
            .register_with(&mut manager, Some(1), || now, || Err(FocusError::Platform))
            .unwrap();
        now = discovery.retry_deadline().unwrap();
        discovery
            .register_with(&mut manager, None, || now, || unreachable!())
            .unwrap();
        assert_eq!(discovery.retry_deadline(), None);

        for attempt in 2..=PLATFORM_DISCOVERY_ATTEMPTS {
            discovery
                .register_with(&mut manager, Some(1), || now, || Err(FocusError::Stale))
                .unwrap();
            if attempt < PLATFORM_DISCOVERY_ATTEMPTS {
                now = discovery.retry_deadline().unwrap();
            }
        }
        assert_eq!(discovery.retry_deadline(), None);
        discovery
            .register_with(&mut manager, Some(1), || now, || unreachable!())
            .unwrap();
    }

    #[test]
    fn platform_registration_does_not_retry_permanent_failures() {
        let mut manager = Manager::default();
        let now = Instant::now();
        for error in [FocusError::Unsupported, FocusError::Ambiguous] {
            let mut discovery = PlatformDiscovery::default();
            discovery
                .register_with(&mut manager, Some(1), || now, || Err(error))
                .unwrap();
            assert_eq!(discovery.retry_deadline(), None);
            discovery
                .register_with(&mut manager, Some(1), || now, || unreachable!())
                .unwrap();
        }
    }

    #[test]
    fn manual_and_next_attention_use_the_same_alternate_focus_adapter() {
        use std::{cell::RefCell, rc::Rc};

        use crate::{
            attention_queue::AttentionItem, session_focus::test_adapter,
            terminal_host::AttentionObservation,
        };

        for error in [None, Some(FocusError::Stale), Some(FocusError::Platform)] {
            paired_session(|browser, view, owner, _, id, key| {
                let owner = Rc::new(RefCell::new(std::mem::take(owner)));
                assert!(
                    owner
                        .borrow()
                        .publish_attention(
                            id,
                            &key,
                            Some(AttentionObservation {
                                item: AttentionItem::Completed("review".into()),
                                first_observed_ns: None,
                                hosted_waiting_sequence: None,
                            })
                        )
                        .unwrap()
                );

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
                assert!(owner.borrow().attention_control(id, &key).is_some());

                route(&mut || attention::next(browser, view));
                assert_eq!(
                    view.attention.notice(),
                    error.map(|_| "No reachable sessions need attention")
                );
                assert_eq!(view.terminals.borrow().active, None);
                assert!(owner.borrow().attention_control(id, &key).is_some());

                if error.is_some() {
                    handle_jump_failure(browser, view, KeyCode::Tab.into());
                    handle_jump_failure(browser, view, KeyCode::Enter.into());
                    assert_eq!(view.terminals.borrow().active, Some(id));
                    assert!(
                        view.terminals
                            .borrow()
                            .attention_control(id, &key)
                            .is_none()
                    );
                    assert!(owner.borrow().attention_control(id, &key).is_some());
                }
            });
        }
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
            view.toggle_drawer();
            assert_eq!(
                super::super::handle_mapped_key(browser, view, enter),
                Action::Continue
            );
            assert!(
                view.session_jump_failure.is_some(),
                "sole-session folder entry uses shared navigation"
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

    #[test]
    fn swap_here_moves_pending_review_and_same_running_preview() {
        use crate::{
            checkout_preview::ReviewStep, domain::RuntimeStatus,
            terminal_host::checkout_preview::Command as PreviewCommand,
        };
        use std::{
            fs,
            path::Path,
            time::{Duration, Instant},
        };

        with_test_views(|first, second, first_worker| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let temp = tempfile::tempdir().unwrap();
                let mut browser = super::super::cleanup_tests::entry_fixture(2, 1);
                let mut other_browser = super::super::cleanup_tests::entry_fixture(2, 1);
                let sessions = browser.visible();
                let mut left = View::default();
                let mut right = View::default();
                *left.terminals.get_mut() = first;
                *right.terminals.get_mut() = second;
                let mut ids = Vec::new();
                let mut folders = Vec::new();
                for (index, (view, session)) in [&mut left, &mut right]
                    .into_iter()
                    .zip(&sessions)
                    .enumerate()
                {
                    let folder = temp.path().join(format!("checkout-{index}"));
                    fs::create_dir(&folder).unwrap();
                    let git = std::process::Command::new("git")
                        .args(["init", "--quiet"])
                        .current_dir(&folder)
                        .output()
                        .unwrap();
                    assert!(git.status.success(), "{:?}", git.stderr);
                    fs::create_dir(folder.join(".aiproj")).unwrap();
                    fs::write(
                        folder.join(".aiproj/launcher"),
                        "command = [\"/bin/sh\", \"preview.sh\"]",
                    )
                    .unwrap();
                    fs::write(
                        folder.join("preview.sh"),
                        r#"
                        echo "$$" >> child-pids
                        echo preview-ready
                        while test ! -e continue-preview; do sleep 0.02; done
                        echo preview-continued
                        while :; do sleep 0.02; done
                    "#,
                    )
                    .unwrap();
                    let manager = view.terminals.get_mut();
                    manager
                        .register_view(Some(PlatformRegistration::test_raw(1, "{}")))
                        .unwrap();
                    manager.area = Rect::new(0, 0, 80, 20);
                    manager
                        .launch(
                            &LaunchCommand {
                                executable: "/bin/sleep".into(),
                                args: vec!["60".into()],
                                cwd: folder.clone(),
                                env: Vec::new(),
                            },
                            Some(session.key.clone()),
                            session.title.clone(),
                        )
                        .unwrap();
                    let id = manager.active.unwrap();
                    manager.publish_display(Some(id)).unwrap();
                    ids.push(id);
                    folders.push(folder);
                }

                left.terminals.get_mut().wake_display_poll();
                left.terminals.get_mut().poll();
                browser.set_hosted_sessions(left.terminals.get_mut().hosted_sessions(&browser));

                let mut display =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(88, 28)).unwrap();
                fn draw_contents(
                    view: &View,
                    browser: &Browser,
                    display: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
                ) -> String {
                    display
                        .draw(|frame| super::super::draw(frame, browser, view))
                        .unwrap();
                    display
                        .backend()
                        .buffer()
                        .content()
                        .iter()
                        .map(|cell| cell.symbol())
                        .collect()
                }

                async fn tick(view: &mut View, browser: &Browser) {
                    let owner = view.checkout_preview_owner(browser);
                    view.checkout_preview
                        .update(
                            owner.as_ref(),
                            true,
                            true,
                            |_| RuntimeStatus::Idle,
                            |_, _| None,
                        )
                        .await;
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }

                fn publish(view: &mut View, id: u64, turn: &str) {
                    let mut review = attention::transfer_review(view, Some(id)).unwrap();
                    review.turn = Some(turn.into());
                    assert!(
                        view.terminals
                            .get_mut()
                            .publish_view(Some(id), None, Some(review))
                            .unwrap()
                    );
                }

                for ((view, browser), (&id, turn)) in
                    [(&mut left, &browser), (&mut right, &other_browser)]
                        .into_iter()
                        .zip(ids.iter().zip(["alpha-turn", "beta-turn"]))
                {
                    let owner = view.checkout_preview_owner(browser).unwrap();
                    attention::open_preview(view, owner);
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while !view.checkout_preview.has_dialog() {
                        assert!(Instant::now() < deadline);
                        tick(view, browser).await;
                    }
                    assert!(draw_contents(view, browser, &mut display).contains("What to review"));
                    assert!(matches!(
                        attention::transfer_review(view, Some(id)).unwrap().step,
                        ReviewStep::Confirm(..)
                    ));
                    publish(view, id, turn);
                }

                right.checkout_preview.scroll_to(3);
                let pending_step = attention::transfer_review(&right, Some(ids[1]))
                    .unwrap()
                    .step;
                publish(&mut right, ids[1], "beta-turn");

                // Bring the first preview up through the normal approval control.
                let owner = left.checkout_preview_owner(&browser).unwrap();
                let stale_channel = left
                    .terminals
                    .get_mut()
                    .checkout_preview_channel(&owner)
                    .unwrap();
                draw_contents(&left, &browser, &mut display);
                left.checkout_preview
                    .input(Event::Key(KeyCode::Enter.into()), |_| RuntimeStatus::Idle);
                let deadline = Instant::now() + Duration::from_secs(4);
                while !draw_contents(&left, &browser, &mut display).contains("preview-ready") {
                    assert!(Instant::now() < deadline);
                    tick(&mut left, &browser).await;
                }
                let pids = |folder: &Path| fs::read_to_string(folder.join("child-pids")).unwrap();
                let original = pids(&folders[0]);
                let pid: libc::pid_t = original.trim().parse().unwrap();
                publish(&mut left, ids[0], "alpha-turn");

                // Open the picker despite the running preview, then use the same Actions entry
                // a user would select. The other session is still awaiting preview approval.
                let shortcut = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT);
                super::super::handle_key(&mut browser, &mut left, shortcut);
                left.open_sessions.as_mut().unwrap().selected = Some(sessions[1].key.clone());
                super::super::handle_mapped_key(&mut browser, &mut left, KeyCode::Char('?').into());
                left.help_query = "swap here".into();
                super::super::handle_mapped_key(&mut browser, &mut left, KeyCode::Enter.into());
                assert!(stale_channel.call(PreviewCommand::Stop).is_err());
                drop(stale_channel);
                left.checkout_preview.shutdown().await;

                for (view, browser, id, turn) in [
                    (&mut left, &mut browser, ids[1], "beta-turn"),
                    (&mut right, &mut other_browser, ids[0], "alpha-turn"),
                ] {
                    view.terminals.get_mut().wake_display_poll();
                    view.terminals.get_mut().poll();
                    let swapped = view.terminals.get_mut().take_swap().unwrap();
                    apply_swap(browser, view, *swapped);
                    assert_eq!(view.terminals.get_mut().active, Some(id));
                    let review = attention::transfer_review(view, Some(id)).unwrap();
                    assert_eq!(review.turn.as_deref(), Some(turn));
                    assert!(
                        view.terminals
                            .get_mut()
                            .publish_view(Some(id), None, Some(review))
                            .unwrap()
                    );
                }
                assert_eq!(
                    attention::transfer_review(&left, Some(ids[1]))
                        .unwrap()
                        .step,
                    pending_step
                );
                assert!(left.checkout_preview.has_dialog());
                assert!(
                    draw_contents(&left, &browser, &mut display)
                        .contains("Launch checkout preview?")
                );
                assert!(!folders[1].join("child-pids").exists());
                assert!(right.checkout_preview.shows_review(Some(ids[0])));
                assert!(
                    draw_contents(&right, &other_browser, &mut display).contains("preview-ready")
                );

                // Closing the window that launched the preview leaves the receiving owner
                // in charge of the same child. Ask it to emit another line after that exit.
                drop(left);
                first_worker.join().unwrap();
                fs::write(folders[0].join("continue-preview"), "").unwrap();
                let deadline = Instant::now() + Duration::from_secs(4);
                while !draw_contents(&right, &other_browser, &mut display)
                    .contains("preview-continued")
                {
                    assert!(Instant::now() < deadline);
                    tick(&mut right, &other_browser).await;
                }
                assert_eq!(pids(&folders[0]), original);
                right
                    .checkout_preview
                    .review_input(Event::Key(KeyCode::F(5).into()));
                let deadline = Instant::now() + Duration::from_secs(4);
                while right.checkout_preview.owns_review(Some(ids[0])) {
                    assert!(Instant::now() < deadline);
                    tick(&mut right, &other_browser).await;
                }
                // SAFETY: signal zero checks that the reported, reaped child PID is gone.
                assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
                assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
                assert_eq!(pids(&folders[0]), original);
            });
        });
    }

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
            assert_eq!(manager_display(view), None);
        });
    }
}
