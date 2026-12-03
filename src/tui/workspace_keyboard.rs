use super::*;
use crossterm::event::ModifierKeyCode;

#[derive(Default)]
pub struct State {
    pub(super) alt_down: u8,
    pub(super) saved_git_focus: Option<(bool, bool, usize)>,
    folder_actions: bool,
    git_actions: bool,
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
