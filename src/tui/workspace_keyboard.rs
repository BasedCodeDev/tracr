use super::*;
use crossterm::event::ModifierKeyCode;

#[derive(Default)]
pub struct State {
    pub(super) alt_down: u8,
    pub(super) saved_git_focus: Option<(bool, bool, usize)>,
    folder_actions: bool,
    git_actions: bool,
}

pub(super) fn normalize_mode_key(
    mut key: KeyEvent,
    raw: Option<&crate::terminal_input::Key>,
) -> KeyEvent {
    let shifted_alt = KeyModifiers::ALT | KeyModifiers::SHIFT;
    let shifted_ctrl = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    if key.modifiers != KeyModifiers::ALT
        && key.modifiers != shifted_alt
        && key.modifiers != shifted_ctrl
    {
        return key;
    }

    // Enhanced protocols can carry the actual and shifted keys separately.
    let unshifted = raw
        .and_then(|key| char::from_u32(key.code))
        .map(KeyCode::Char)
        .unwrap_or(key.code);
    key.code = match unshifted {
        KeyCode::Char('1'..='3') => unshifted,
        KeyCode::Char('!') => KeyCode::Char('1'),
        KeyCode::Char('@') => KeyCode::Char('2'),
        KeyCode::Char('#') => KeyCode::Char('3'),
        KeyCode::Char('~') => KeyCode::Char('`'),
        KeyCode::Char('`') if key.modifiers != KeyModifiers::ALT => unshifted,
        _ => return key,
    };
    if matches!(unshifted, KeyCode::Char('!' | '@' | '#' | '~')) {
        // Legacy Alt shortcuts arrive as Alt plus the shifted character.
        key.modifiers.insert(KeyModifiers::SHIFT);
    }
    key
}

fn numbered_shortcut(key: KeyEvent, alt_unshifted: bool) -> Option<usize> {
    let shifted = key.modifiers == KeyModifiers::ALT | KeyModifiers::SHIFT
        || key.modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    if (shifted || (alt_unshifted && key.modifiers == KeyModifiers::ALT))
        && let KeyCode::Char(c @ '1'..='3') = key.code
    {
        return Some((c as u8 - b'1') as usize);
    }
    None
}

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

    pub(super) fn workspace_modifier_input(&mut self, event: &Event) -> bool {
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
        false
    }

    pub(super) fn workspace_mode_key(&mut self, browser: &mut Browser, key: KeyEvent) -> bool {
        let activity = matches!(self.workflow_modal(), Some(Modal::OpenSessions(_)));
        let Some(tab) = numbered_shortcut(key, self.drawer_open || activity) else {
            return false;
        };
        let accepts_shortcut = self.checkout_modal().is_none()
            && (activity
                || self.workspace_has_input()
                || (self.terminal_focused() && self.terminals.borrow().active.is_some()));
        if !accepts_shortcut {
            return false;
        }
        if key.kind == KeyEventKind::Press {
            if activity {
                self.open_sessions = None;
            }
            if !self.drawer_open {
                // Let a suspended workspace dialog keep ownership when reopening.
                self.select_dialog_area(true);
                self.drawer_open = true;
                let has_dialog = !self.workspace_has_input();
                self.drawer_open = false;
                self.select_dialog_area(false);
                if has_dialog {
                    self.toggle_drawer();
                    return true;
                }
            }
            self.select_workspace_mode(browser, tab);
            if tab == 0 {
                self.workspace_keyboard.folder_actions = false;
            }
        }
        true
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
mod tests {
    use super::*;
    use crate::terminal_input::Key;

    #[test]
    fn direct_shortcut_resumes_a_suspended_workspace_dialog() {
        let mut browser = Browser::new(vec![]);
        let mut view = selected_workspace_view(&browser, 1);
        view.terminals.get_mut().active = Some(7);
        view.error_dialog = Some(crate::error_dialog::ErrorDialog::information(
            "Workspace result",
            "Review the result",
        ));
        view.toggle_drawer();
        assert!(!view.drawer_open);
        assert!(view.error_dialog.is_none());

        let chooser = KeyEvent::new(KeyCode::Char('1'), KeyModifiers::ALT | KeyModifiers::SHIFT);
        assert!(view.workspace_mode_key(&mut browser, chooser));
        assert!(view.drawer_open);
        assert_eq!(view.context(), 1);
        assert!(matches!(view.workflow_modal(), Some(Modal::Error(_))));
    }

    #[test]
    fn mode_shortcuts_normalize_rich_and_legacy_keys() {
        for (base, shifted, tab) in [('1', '!', 0), ('2', '@', 1), ('3', '#', 2)] {
            let rich = Key {
                code: base.into(),
                shifted: Some('§'.into()),
                base: None,
                modifiers: 5,
                kind: KeyEventKind::Press,
                text: vec![],
            };
            let normalized = normalize_mode_key(rich.ui(), Some(&rich));
            assert_eq!(normalized.code, KeyCode::Char(base));
            assert_eq!(numbered_shortcut(normalized, false), Some(tab));
            let legacy = KeyEvent::new(KeyCode::Char(shifted), KeyModifiers::ALT);
            assert_eq!(
                numbered_shortcut(normalize_mode_key(legacy, None), false),
                Some(tab)
            );
            let plain_alt = KeyEvent::new(KeyCode::Char(base), KeyModifiers::ALT);
            assert_eq!(numbered_shortcut(plain_alt, false), None);
            assert_eq!(numbered_shortcut(plain_alt, true), Some(tab));
        }

        let grave = Key {
            code: '`'.into(),
            shifted: Some('§'.into()),
            base: None,
            modifiers: 5,
            kind: KeyEventKind::Press,
            text: vec![],
        };
        assert!(bindings::sessions_toggle_key(normalize_mode_key(
            grave.ui(),
            Some(&grave)
        )));
    }
}
