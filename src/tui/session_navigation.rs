use std::io;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{Frame, layout::Rect, widgets::Paragraph};

use super::{Action, Browser, Command, MenuEntry, OpenSessionPicker, View, attention};
use crate::{
    domain::SessionKey,
    inline_terminal::Manager,
    modal,
    session_focus::{self, FocusError, REGISTRATION_VERSION},
    terminal_host::{Destination, DestinationLookup, PlatformRegistration},
};

pub(super) fn discover_platform() -> Option<PlatformRegistration> {
    Some(PlatformRegistration {
        version: REGISTRATION_VERSION,
        payload: session_focus::discover_current().ok()?,
    })
}

fn focus_payload(destination: &Destination) -> Option<&str> {
    let platform = destination.platform.as_ref()?;
    (platform.version == REGISTRATION_VERSION).then_some(&platform.payload)
}

/// Shared by manual and Attention navigation. The caller may supply an additional
/// check for the specific attention item it is acting on.
pub(super) fn focus_session_destination(
    terminals: &Manager,
    destination: &Destination,
    mut still_eligible: impl FnMut() -> bool,
) -> Result<(), FocusError> {
    let payload = focus_payload(destination).ok_or(FocusError::Unsupported)?;
    session_focus::focus_if(payload, || {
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
    if focus_payload(&destination).is_none() {
        return Vec::new();
    }
    let section = match view.context() {
        _ if view.open_sessions.is_some() => "Sessions",
        0 => "Folders",
        1 => "Sessions",
        _ => "Git",
    };
    [
        (Command::MoveToSession(id), "Move to"),
        (Command::SpectateSession(id), "Spectate here"),
    ]
    .into_iter()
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
    open_with_focus(browser, view, id, key, |terminals, destination| {
        focus_session_destination(terminals, destination, || true)
    })
}

fn open_with_focus(
    browser: &mut Browser,
    view: &mut View,
    id: u64,
    key: Option<&SessionKey>,
    focus: impl FnOnce(&Manager, &Destination) -> Result<(), FocusError>,
) -> OpenOutcome {
    let previous = view.terminals.borrow().active;
    if !view.terminals.borrow().is_hosted() {
        super::open_terminal(view, id);
        if view.message.is_some() {
            return OpenOutcome::Failed;
        }
        open_local(browser, view, id, previous);
        return OpenOutcome::Opened;
    }

    let attachment = view.terminals.borrow_mut().open_existing(id, false, key);
    match attachment {
        Ok(None) => {
            open_local(browser, view, id, previous);
            OpenOutcome::Opened
        }
        Ok(Some(destination)) => match focus(&view.terminals.borrow(), &destination) {
            Ok(()) => OpenOutcome::Jumped,
            Err(error) => {
                view.session_jump_failure = Some(JumpFailure {
                    id,
                    key: destination.key,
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

pub(super) fn spectate(browser: &mut Browser, view: &mut View, id: u64, key: Option<&SessionKey>) {
    let previous = view.terminals.borrow().active;
    let result = view.terminals.borrow_mut().spectate(id, key);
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
    let terminals = view.terminals.borrow();
    // The owned manager is also used for Git previews and remembers folder views
    // even when its panel is hidden. A focused Attention review can replace the
    // terminal cells while the view continues to display the same session.
    if terminals.visible {
        terminals.active
    } else {
        attention::displayed_review(view).filter(|id| terminals.active == Some(*id))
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
    id: u64,
    key: Option<SessionKey>,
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
                let id = failure.id;
                let previous = view.terminals.borrow().active;
                let opened =
                    view.terminals
                        .borrow_mut()
                        .open_existing(id, true, failure.key.as_ref());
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
                .register_view(Some(PlatformRegistration {
                    version: REGISTRATION_VERSION,
                    payload: "{}".into(),
                }))
                .unwrap();
            first
                .launch(&command, Some(session.key.clone()), session.title)
                .unwrap();
            let id = first.active.unwrap();
            first.publish_display(Some(id)).unwrap();
            second.register_view(None).unwrap();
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
    fn session_navigation_keeps_source_state_on_jump_and_races() {
        paired_session(|browser, view, first, command, id, key| {
            view.editing = true;
            view.search_query = "Session".into();
            view.search_selected = Some(key.clone());
            let original = browser.selected.clone();
            let unmatched = "does not match";
            browser.query = unmatched.into();
            assert!(
                open_with_focus(browser, view, id, Some(&key), |terminals, destination| {
                    assert_eq!(destination.terminal, id);
                    assert!(
                        terminals
                            .revalidate_destination(destination.clone())
                            .unwrap()
                    );
                    Ok(())
                }) == OpenOutcome::Jumped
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
                ["Move to", "Spectate here"]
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
            spectate(browser, view, id, None);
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
    fn session_navigation_registers_the_drawn_terminal_under_the_picker() {
        paired_session(|browser, view, _, _, id, _| {
            spectate(browser, view, id, None);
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
