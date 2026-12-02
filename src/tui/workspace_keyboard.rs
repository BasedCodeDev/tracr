use super::*;
use crossterm::event::ModifierKeyCode;

#[derive(Default)]
pub struct State {
    pub(super) alt_down: u8,
    pub(super) saved_git_focus: Option<(bool, bool, usize)>,
    folder_actions: bool,
    git_actions: bool,
}

const TABS: [usize; 4] = [3, 0, 1, 2];

pub(super) fn digit(tab: usize) -> String {
    TABS.iter()
        .position(|id| *id == tab)
        .map(|i| (i + 1).to_string())
        .unwrap_or_default()
}

impl View {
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

    pub(super) fn workspace_input(&mut self, event: &Event) -> bool {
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
        if let KeyCode::Char(c @ '1'..='4') = key.code
            && key.modifiers == KeyModifiers::ALT
            && self.workspace_has_input()
        {
            let tab = TABS[(c as u8 - b'1') as usize];
            if key.kind == KeyEventKind::Press && (tab != 2 || self.history.present()) {
                self.show_workspace_tab(tab);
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
