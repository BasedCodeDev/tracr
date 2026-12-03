use super::*;
use crossterm::event::ModifierKeyCode;

#[derive(Default)]
pub struct State {
    pub(super) alt_down: u8,
    pub(super) saved_git_focus: Option<(bool, bool, usize)>,
    pub(super) first_backtick: Option<FirstTap>,
    folder_actions: bool,
    git_actions: bool,
}

pub(super) struct FirstTap {
    deadline: std::time::Instant,
    was_open: bool,
    defer_layer_close: bool,
    revealed_dialog: bool,
}

const DOUBLE_TAP: Duration = Duration::from_millis(400);

impl View {
    pub(super) fn default_workspace_key(&self, key: KeyEvent) -> KeyEvent {
        if key.code != KeyCode::Char('`') || !key.modifiers.is_empty() {
            return key;
        }
        let exits = match self.checkout_modal().or_else(|| self.workflow_modal()) {
            Some(Modal::Search) => self.search_control != 0,
            Some(Modal::Help) => self.help_control != 0,
            Some(Modal::TranscriptDraft(_) | Modal::Bindings(_)) => false,
            Some(Modal::CheckoutSetup) => !self.checkout_preview.command_field_focused(),
            Some(Modal::WorktreeCreate(dialog)) => !dialog.text_field_focused(),
            Some(Modal::Discard(dialog)) => !dialog.text_field_focused(),
            Some(Modal::ChooseFolder(dialog)) => dialog.picker.focus != 0,
            Some(Modal::FolderMove(dialog)) => {
                dialog.busy
                    || dialog.plan.is_some()
                    || !dialog.picker.as_ref().is_some_and(|p| p.focus == 0)
            }
            Some(Modal::Relink(dialog)) => {
                dialog.busy
                    || dialog.reviewing()
                    || dialog.picker.as_ref().is_some_and(|p| p.focus != 0)
            }
            Some(_) => true,
            None => {
                self.drawer_open
                    && !(self.workspace_sessions && self.editing && self.search_control == 0)
            }
        };
        if exits {
            KeyEvent {
                code: KeyCode::Esc,
                ..key
            }
        } else {
            key
        }
    }

    fn workspace_has_input(&self) -> bool {
        self.drawer_open && !self.modal_open() && self.checkout_modal().is_none()
    }

    pub(super) fn show_tab_hints(&self) -> bool {
        self.workspace_keyboard.alt_down != 0 && self.workspace_has_input()
    }

    pub(super) fn tab_hint_inset(&self, shell: Rect) -> u16 {
        // Use the existing top padding when possible; keep the title border intact on small screens.
        u16::from(
            self.show_tab_hints()
                && crate::modal::shell_padding(shell.width, shell.height).top == 0,
        )
    }

    pub(super) fn deferred_close_deadline(&self) -> Option<std::time::Instant> {
        self.workspace_keyboard
            .first_backtick
            .as_ref()
            .filter(|tap| tap.defer_layer_close)
            .map(|tap| tap.deadline)
    }

    pub(super) fn toggle_workspace_for_shortcut(&mut self) {
        if self.deferred_close_deadline().is_none() {
            self.toggle_drawer();
            let revealed_dialog = self.modal_open() || self.checkout_modal().is_some();
            if let Some(first) = &mut self.workspace_keyboard.first_backtick {
                first.revealed_dialog = revealed_dialog;
            }
        }
    }

    fn finish_single_tap(&mut self, browser: &mut Browser) -> bool {
        if self
            .workspace_keyboard
            .first_backtick
            .take()
            .is_some_and(|tap| tap.defer_layer_close)
            && self.workspace_has_input()
        {
            self.toggle_drawer();
            workspace_transfer::restore_if_closed(browser, self);
            return true;
        }
        false
    }

    pub(super) fn expire_picker_tap(
        &mut self,
        browser: &mut Browser,
        now: std::time::Instant,
    ) -> bool {
        self.workspace_keyboard
            .first_backtick
            .as_ref()
            .is_some_and(|tap| now > tap.deadline)
            && self.finish_single_tap(browser)
    }

    pub(super) fn picker_gesture(
        &mut self,
        browser: &mut Browser,
        event: &Event,
        now: std::time::Instant,
    ) -> bool {
        if self.expire_picker_tap(browser, now) && matches!(event, Event::Mouse(_)) {
            return true;
        }
        let tick = match event {
            Event::Key(key)
                if key.code == KeyCode::Char('`')
                    && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::ALT) =>
            {
                Some(*key)
            }
            // Enhanced keyboards can report Alt release between the two taps.
            Event::Key(key)
                if matches!(
                    key.code,
                    KeyCode::Modifier(ModifierKeyCode::LeftAlt | ModifierKeyCode::RightAlt)
                ) =>
            {
                return false;
            }
            _ => None,
        };
        if let Some(key) = tick
            && key.kind != KeyEventKind::Press
        {
            // The first tap can expose a live terminal. Keep its release and
            // autorepeat events out of the hosted session.
            return self.workspace_keyboard.first_backtick.is_some();
        }
        if tick.is_some()
            && let Some(first) = self.workspace_keyboard.first_backtick.take()
        {
            // The first tap may have uncovered a parked dialog. Return to the
            // original surface before deciding which workflow owns the picker.
            if !first.revealed_dialog && (self.modal_open() || self.checkout_modal().is_some()) {
                return true;
            }
            if self.drawer_open != first.was_open {
                self.toggle_drawer();
            }
            if !self.modal_open() && self.checkout_modal().is_none() {
                execute_command(Command::OpenSessions, browser, self);
            }
            return true;
        }
        if self.finish_single_tap(browser) && matches!(event, Event::Mouse(_)) {
            // The pointer targets belong to the transferred menu we just closed.
            return true;
        }
        // Recognize the physical gesture only when its first tap still owns
        // the Workspace toggle in this context. Other bindings dispatch normally.
        if let Some(key) = tick
            && drawer_shortcut(key)
            && !self.modal_open()
            && self.checkout_modal().is_none()
            && self
                .bindings
                .translate(browser, self, key)
                .is_some_and(drawer_shortcut)
        {
            self.workspace_keyboard.first_backtick = Some(FirstTap {
                deadline: now + DOUBLE_TAP,
                was_open: self.drawer_open,
                revealed_dialog: false,
                // Dismissing a transferred layer consumes its saved workflows.
                // Commit that single tap once a second press has been ruled out.
                defer_layer_close: self.drawer_open
                    && self.transferred_workspace.depth() > 0
                    && self.terminals.borrow().active.is_some(),
            });
        }
        false
    }

    pub(super) fn workspace_input(&mut self, browser: &Browser, event: &Event) -> bool {
        if matches!(event, Event::FocusLost) {
            self.workspace_keyboard.alt_down = 0;
        }
        let Event::Key(key) = event else { return false };
        if let KeyCode::Modifier(
            modifier @ (ModifierKeyCode::LeftAlt | ModifierKeyCode::RightAlt),
        ) = key.code
        {
            let mask = if modifier == ModifierKeyCode::LeftAlt {
                1
            } else {
                2
            };
            if key.kind == KeyEventKind::Release {
                self.workspace_keyboard.alt_down &= !mask;
            } else {
                self.workspace_keyboard.alt_down |= mask;
            }
            return self.workspace_has_input();
        }
        if let KeyCode::Char(c @ '1'..='3') = key.code
            && key.modifiers == KeyModifiers::ALT
            && self.workspace_has_input()
        {
            let tab = (c as u8 - b'1') as usize;
            if key.kind == KeyEventKind::Press
                && (tab != 2 || selected_git_repository(browser).is_some())
            {
                self.show_workspace_tab(tab);
                if tab == 0 {
                    self.workspace_keyboard.folder_actions = false;
                }
            }
            return true;
        }
        false
    }

    pub(super) fn actions_focus_mut(&mut self) -> Option<&mut bool> {
        match self.context() {
            0 => Some(&mut self.workspace_keyboard.folder_actions),
            2 if !self.git_zoomed => Some(&mut self.workspace_keyboard.git_actions),
            _ => None,
        }
    }

    pub(super) fn workspace_actions_focused(&self) -> bool {
        self.drawer_open
            && match self.context() {
                0 => self.workspace_keyboard.folder_actions,
                1 => self.search_control == 8,
                2 if !self.git_zoomed => self.workspace_keyboard.git_actions,
                _ => false,
            }
    }

    pub(super) fn focus_search_results(&mut self) {
        self.show_workspace_tab(1);
        self.search_control = 4;
    }
}

#[cfg(test)]
mod gesture_tests {
    use super::*;
    use std::time::Instant;

    const FIRST: KeyEvent = KeyEvent::new(KeyCode::Char('`'), KeyModifiers::ALT);
    const PLAIN: KeyEvent = KeyEvent::new(KeyCode::Char('`'), KeyModifiers::NONE);

    #[test]
    fn double_backtick_recognizes_both_second_taps_and_ignores_key_up() {
        for second in [FIRST, PLAIN] {
            let mut view = View::default();
            let mut browser = Browser::new(vec![]);
            let now = Instant::now();
            view.show_workspace_tab(0);
            handle_key(&mut browser, &mut view, FIRST);
            assert!(view.drawer_open && view.open_sessions.is_none());
            for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
                handle_key(&mut browser, &mut view, KeyEvent { kind, ..FIRST });
                assert!(view.open_sessions.is_none());
            }
            let alt_up = Event::Key(KeyEvent::new_with_kind(
                KeyCode::Modifier(ModifierKeyCode::LeftAlt),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            ));
            assert!(!view.picker_gesture(&mut browser, &alt_up, now));
            handle_key(&mut browser, &mut view, second);
            assert!(view.open_sessions.is_some());
        }
    }

    #[test]
    fn double_backtick_cancels_on_timeout_other_input_and_focus_loss() {
        for interrupted in [
            None,
            Some(Event::FocusLost),
            Some(Event::Paste("text".into())),
            Some(Event::Key(KeyCode::Char('x').into())),
        ] {
            let mut view = View::default();
            let mut browser = Browser::new(vec![]);
            let now = Instant::now();
            assert!(!view.picker_gesture(&mut browser, &Event::Key(FIRST), now));
            let next = if let Some(event) = interrupted {
                assert!(!view.picker_gesture(&mut browser, &event, now));
                now
            } else {
                now + DOUBLE_TAP + Duration::from_millis(1)
            };
            assert!(!view.picker_gesture(&mut browser, &Event::Key(PLAIN), next));
            assert!(view.open_sessions.is_none());
            let repeat = Event::Key(KeyEvent {
                kind: KeyEventKind::Repeat,
                ..PLAIN
            });
            assert!(!view.picker_gesture(&mut browser, &repeat, next));
        }
    }

    #[test]
    fn double_backtick_distinguishes_a_parked_dialog_from_a_new_foreground_dialog() {
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        view.terminals.get_mut().active = Some(1);
        view.show_workspace_tab(0);
        view.help = true;
        view.toggle_drawer();
        assert!(!view.help);
        handle_key(&mut browser, &mut view, FIRST);
        assert!(view.drawer_open && view.help);
        handle_key(&mut browser, &mut view, PLAIN);
        assert!(view.open_sessions.is_some());

        let mut view = View::default();
        view.terminals.get_mut().active = Some(1);
        handle_key(&mut browser, &mut view, FIRST);
        view.help = true;
        handle_key(&mut browser, &mut view, PLAIN);
        assert!(view.drawer_open && view.help && view.open_sessions.is_none());
    }

    #[test]
    fn double_backtick_respects_the_first_key_binding_and_dialog_owner() {
        let mut browser = Browser::new(vec![]);
        let now = Instant::now();
        let mut view = View {
            bindings: bindings::Bindings::from_config(
                "unused.toml".into(),
                "[keybindings]\n\"drawer.toggle\" = [\"F10\"]",
            )
            .unwrap(),
            ..View::default()
        };
        assert!(!view.picker_gesture(&mut browser, &Event::Key(FIRST), now));
        assert!(!view.picker_gesture(&mut browser, &Event::Key(PLAIN), now));

        let mut view = View {
            help: true,
            ..View::default()
        };
        assert!(!view.picker_gesture(&mut browser, &Event::Key(FIRST), now));
        view.help = false;
        assert!(!view.picker_gesture(&mut browser, &Event::Key(PLAIN), now));
    }
}
