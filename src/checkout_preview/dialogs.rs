use super::{
    Approval, EditorDraft, Position, Recipe, ReviewStep,
    review::Review,
    settings::{Change, Scope, Settings, validate},
};
use crate::modal::{self, Button};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Paragraph, Wrap},
};
use std::{cell::Cell, sync::Arc};
use tokio::task::JoinHandle;

pub(super) enum Action {
    Close,
    Launch,
    Retry,
    Edit,
    Save(Change, bool),
    Reload,
}

pub(super) enum Dialog {
    Confirm(Confirmation),
    Edit(Box<Editor>),
    Failure(Failure),
}

impl Dialog {
    pub(super) fn review_step(&self) -> ReviewStep {
        match self {
            Self::Confirm(dialog) => {
                ReviewStep::Confirm(dialog.recipe.clone(), dialog.scroll.position())
            }
            Self::Edit(editor) => ReviewStep::Edit(editor.draft()),
            Self::Failure(dialog) => {
                ReviewStep::Failure(dialog.error.clone(), dialog.scroll.position())
            }
        }
    }

    pub fn draw(&self, frame: &mut Frame<'_>, keys: &dyn Fn(&str) -> String) {
        match self {
            Self::Confirm(dialog) => dialog.draw(frame, keys),
            Self::Edit(dialog) => dialog.draw(frame, false, keys),
            Self::Failure(dialog) => dialog.draw(frame, keys),
        }
    }

    pub fn draw_review(
        &self,
        frame: &mut Frame<'_>,
        name: &str,
        branch: Option<&str>,
        review: &Review,
        approved: bool,
        keys: &dyn Fn(&str) -> String,
    ) {
        if let Self::Confirm(dialog) = self {
            let details = (!approved).then(|| dialog.launch_details());
            dialog.scroll.draw(
                frame,
                PreviewDialog::Launch {
                    header: Some((name, branch)),
                },
                |width| {
                    let mut lines = vec![Line::styled(
                        "What to review",
                        Style::default().add_modifier(Modifier::BOLD),
                    )];
                    review.append_notes(&mut lines, width);
                    if let Some(details) = &details {
                        lines.push(Line::default());
                        lines.extend(details.iter().cloned());
                    }
                    modal::wrap_text(lines)
                },
                keys,
            );
        } else {
            self.draw(frame, keys);
        }
    }

    pub(super) fn mouse_focus(&mut self, control: &modal::Control) -> bool {
        use modal::Control::{Button, Field};
        match (self, control) {
            (Self::Edit(e), Field(_, caret)) if !e.clear && e.command.is_char_boundary(*caret) => {
                e.focus = 0;
                e.caret = *caret;
            }
            (Self::Edit(e), Button(i, label)) => {
                e.focus = if e.clear {
                    *i
                } else if *label == modal::COPY_LABEL {
                    Editor::COPY_FOCUS
                } else if *label == "Save to" {
                    Editor::SCOPE_FOCUS
                } else if let Some(i) = e
                    .buttons()
                    .iter()
                    .position(|b| b.label == *label && b.enabled)
                {
                    Editor::FOOTER_FOCUS + i
                } else {
                    return false;
                };
            }
            (Self::Confirm(d), Button(_, label)) => {
                let Some(i) = Confirmation::BUTTONS.iter().position(|b| b.label == *label) else {
                    return false;
                };
                d.scroll.focus = i;
            }
            (Self::Failure(d), Button(_, label)) => {
                let Some(i) = Failure::BUTTONS.iter().position(|b| b.label == *label) else {
                    return false;
                };
                d.scroll.focus = i;
            }
            _ => return false,
        }
        true
    }

    pub(super) fn scroll_to(&mut self, top: u16) {
        match self {
            Self::Confirm(d) => d.scroll.value = top,
            Self::Failure(d) => d.scroll.value = top,
            Self::Edit(_) => {}
        }
    }
    pub fn input(&mut self, event: Event) -> Option<Action> {
        match (self, event) {
            (Self::Edit(dialog), Event::Paste(text)) => {
                dialog.paste(&text);
                None
            }
            (Self::Edit(dialog), Event::Key(key)) => dialog.key(key),
            (Self::Confirm(dialog), Event::Key(key)) => dialog.key(key),
            (Self::Failure(dialog), Event::Key(key)) => dialog.key(key),
            _ => None,
        }
    }
}

pub(super) struct Editor {
    pub settings: Arc<Settings>,
    settings_version: u64,
    draft_version: u64,
    command: String,
    caret: usize,
    scope: Scope,
    focus: usize,
    setup: bool,
    clear: bool,
    fits: Cell<bool>,
    feedback: Option<(String, bool)>,
    copy_task: Option<JoinHandle<Result<(), String>>>,
}

#[derive(Clone, Copy)]
enum EditButton {
    Cancel,
    Save,
    SaveAndLaunch,
}

impl Editor {
    const COPY_FOCUS: usize = 1;
    const SCOPE_FOCUS: usize = 2;
    const FOOTER_FOCUS: usize = 3;
    const LAUNCH_FOCUS: usize = 5;

    pub fn new(settings: Settings) -> Self {
        let effective = settings.effective();
        let setup = !matches!(effective, Ok(Some(_)));
        let (scope, command) = match &effective {
            Ok(Some((scope, command))) => (*scope, shell_words::join(command)),
            _ if settings.has_override() => (Scope::Local, String::new()),
            _ => (Scope::Shared, String::new()),
        };
        let feedback = effective.err().map(|error| (error, true));
        let settings_version = settings.version();
        Self {
            settings: Arc::new(settings),
            settings_version,
            draft_version: settings_version,
            caret: command.len(),
            command,
            scope,
            focus: 0,
            setup,
            clear: false,
            fits: Cell::new(false),
            feedback,
            copy_task: None,
        }
    }

    pub(super) fn draft(&self) -> EditorDraft {
        EditorDraft {
            command: self.command.clone(),
            caret: self.caret,
            scope: self.scope,
            focus: self.focus,
            clear: self.clear,
            settings_version: self.draft_version,
        }
    }

    pub(super) fn resume(&mut self, draft: EditorDraft) {
        self.command = draft.command;
        self.caret = draft.caret.min(self.command.len());
        while !self.command.is_char_boundary(self.caret) {
            self.caret -= 1;
        }
        self.scope = draft.scope;
        self.focus = draft.focus;
        self.clear = draft.clear;
        self.draft_version = draft.settings_version;
        if self.needs_reload() {
            self.error(
                "Settings changed since the review was opened. Reload the settings and try again."
                    .into(),
            );
        }
    }

    pub fn refresh(&mut self, settings: Settings, cleared: bool) {
        self.settings_version = settings.version();
        self.draft_version = self.settings_version;
        self.settings = Arc::new(settings);
        self.clear = false;
        self.focus = 0;
        if cleared {
            self.scope = Scope::Shared;
            match self.settings.shared_command() {
                Ok(command) => {
                    self.command = command.map_or_else(String::new, shell_words::join);
                    self.caret = self.command.len();
                    self.feedback = Some(("Checkout override removed.".into(), false));
                }
                Err(error) => {
                    self.feedback = Some((error, true));
                }
            }
        } else {
            if self.settings.has_override() {
                self.scope = Scope::Local;
            }
            self.feedback = Some(("Settings reloaded. Your draft is still here.".into(), false));
        }
    }

    pub fn error(&mut self, error: String) {
        self.clear = false;
        self.feedback = Some((error, true));
    }

    pub async fn poll_copy(&mut self) -> bool {
        if !self
            .copy_task
            .as_ref()
            .is_some_and(|task| task.is_finished())
        {
            return false;
        }
        let task = self.copy_task.take().expect("finished copy");
        self.feedback = Some(match task.await {
            Ok(Ok(())) => ("Command copied.".into(), false),
            Ok(Err(error)) => (error, true),
            Err(error) => (format!("Copy failed: {error}"), true),
        });
        true
    }

    fn needs_reload(&self) -> bool {
        self.settings_version != self.draft_version
    }

    fn arguments(&self) -> Result<Vec<String>, String> {
        if self.needs_reload() {
            return Err("Reload the settings before saving.".into());
        }
        let command = shell_words::split(&self.command)
            .map_err(|_| "Close the quote or finish the escaped character.".to_owned())?;
        validate(&command)?;
        self.settings.scope_available(self.scope)?;
        Ok(command)
    }

    fn buttons(&self) -> [Button<EditButton>; 3] {
        let enabled = self.arguments().is_ok();
        [
            button(EditButton::Cancel, "Cancel", true, false),
            button(EditButton::Save, "Save", enabled, false),
            button(EditButton::SaveAndLaunch, "Save & launch", enabled, true),
        ]
    }

    fn copy_button(&self, busy: bool) -> Button<()> {
        button(
            (),
            modal::COPY_LABEL,
            !busy && self.copy_task.is_none(),
            false,
        )
    }

    fn paste(&mut self, text: &str) {
        if self.focus == 0 && !self.clear && self.fits.get() {
            let text: String = text
                .chars()
                .filter_map(|c| match c {
                    '\t' | '\n' => Some(' '),
                    value if !value.is_control() => Some(value),
                    _ => None,
                })
                .collect();
            self.command.insert_str(self.caret, &text);
            self.caret += text.len();
            self.feedback = None;
        }
    }

    fn key(&mut self, key: KeyEvent) -> Option<Action> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        if key.code == KeyCode::Esc {
            if self.clear {
                self.clear = false;
                self.focus = 0;
                return None;
            }
            return Some(Action::Close);
        }
        if !self.fits.get() {
            return None;
        }
        if self.clear {
            if let Some(clear) = select(key, &CLEAR, &mut self.focus) {
                if clear {
                    return Some(Action::Save(Change::ClearOverride, false));
                }
                self.clear = false;
                self.focus = 0;
            }
            return None;
        }
        if key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::CONTROL {
            if key.code == KeyCode::Char('r') {
                return Some(Action::Reload);
            }
            if key.code == KeyCode::Char('d')
                && !self.needs_reload()
                && self.settings.has_override()
            {
                self.clear = true;
                self.focus = 0;
                return None;
            }
        }

        let valid = self.arguments().is_ok();
        let copy = self.copy_button(false);
        let controls = [true, copy.enabled, true, true, valid, valid];
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) && key.kind == KeyEventKind::Press {
            modal::cycle(&mut self.focus, &controls, key.code == KeyCode::BackTab);
            return None;
        }
        if self.focus == 0 {
            if key.code == KeyCode::Enter && key.kind == KeyEventKind::Press {
                if valid {
                    self.focus = Self::LAUNCH_FOCUS;
                }
            } else if modal::edit(&mut self.command, &mut self.caret, key) {
                self.feedback = None;
            }
            return None;
        }
        if self.focus == Self::COPY_FOCUS {
            if modal::activate(key, &[copy], 0).is_some() {
                self.feedback = Some(("Copying command…".into(), false));
                self.copy_task = Some(tokio::spawn(crate::clipboard::copy(self.command.clone())));
            }
            return None;
        }
        if self.focus == Self::SCOPE_FOCUS {
            if matches!(
                key.code,
                KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') | KeyCode::Enter
            ) && key.kind == KeyEventKind::Press
            {
                if !self.needs_reload() && self.settings.has_override() {
                    self.clear = true;
                    self.focus = 0;
                    return None;
                }
                self.feedback = None;
                self.scope = if self.scope == Scope::Shared {
                    Scope::Local
                } else {
                    Scope::Shared
                };
            }
            return None;
        }
        match modal::activate(key, &self.buttons(), self.focus - Self::FOOTER_FOCUS)? {
            EditButton::Cancel => Some(Action::Close),
            action => self.arguments().ok().map(|args| {
                Action::Save(
                    Change::Command(self.scope, args),
                    matches!(action, EditButton::SaveAndLaunch),
                )
            }),
        }
    }

    pub fn draw(&self, frame: &mut Frame<'_>, busy: bool, keys: &dyn Fn(&str) -> String) {
        let title = if self.clear {
            "Use shared command?"
        } else if self.setup {
            "Set up preview"
        } else {
            "Edit preview"
        };
        let inner = modal::shell(frame, title, 68, 16);
        let fits = inner.width >= 29 && inner.height >= 11;
        self.fits.set(fits);
        if !fits {
            modal::static_body(
                frame,
                inner,
                keys(if busy {
                    "Saving…"
                } else {
                    "Enlarge terminal · Esc cancel"
                }),
            );
            return;
        }
        if self.clear {
            let regions = modal::regions(inner);
            modal::static_body(
                frame,
                regions.body,
                "Remove the local preview override for this checkout and load the shared settings.",
            );
            if busy {
                modal::static_body(frame, regions.actions, "Saving…");
            } else {
                modal::buttons(frame, regions.actions, &CLEAR, Some(self.focus));
                modal::static_body(frame, regions.hints, keys("Tab select · Esc back"));
            }
            return;
        }
        let compact = inner.width < 43;
        let rows = Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Min(2),
            Constraint::Length(if compact { 2 } else { 1 }),
            Constraint::Length(1),
        ])
        .split(inner);
        frame.render_widget(
            Paragraph::new(crate::browser::safe_text(
                &self.settings.checkout.root().display().to_string(),
            ))
            .style(Style::default().fg(Color::DarkGray))
            .wrap(Wrap { trim: false }),
            rows[0],
        );
        let example = "e.g. ./scripts/preview --open";
        let command_row = Layout::horizontal([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(11),
        ])
        .split(rows[1]);
        modal::text_field(
            frame,
            command_row[0],
            "Command",
            &self.command,
            self.caret,
            self.focus == 0 && !busy,
            !busy,
        );
        modal::buttons(
            frame,
            command_row[2].inner(Margin::new(0, 1)),
            &[self.copy_button(busy)],
            (self.focus == Self::COPY_FOCUS).then_some(0),
        );
        if !busy {
            modal::control(rows[2], modal::Control::Button(0, "Save to"));
        }
        let scope = match self.scope {
            Scope::Shared => "Shared project",
            Scope::Local => "This checkout only",
        };
        frame.render_widget(
            Paragraph::new(format!(
                "Save to  {scope}{}",
                if self.focus == Self::SCOPE_FOCUS {
                    "  ‹ ›"
                } else {
                    ""
                }
            ))
            .style(Style::default().fg(if self.focus == Self::SCOPE_FOCUS {
                Color::Cyan
            } else {
                Color::Gray
            })),
            rows[2],
        );
        let scope_error = self.settings.scope_available(self.scope).err();
        let validation = (!self.command.is_empty())
            .then(|| self.arguments().err())
            .flatten();
        let issue = self
            .feedback
            .as_ref()
            .map(|(text, error)| (text.as_str(), *error))
            .or_else(|| {
                scope_error
                    .as_deref()
                    .or(validation.as_deref())
                    .map(|entry| (entry, true))
            });
        let local_path = self
            .settings
            .local_path()
            .map(|path| path.display().to_string());
        let detail = match (self.scope, self.command.is_empty()) {
            (_, true) => example,
            (Scope::Shared, false) => "Writes .tracr-preview.toml in this checkout.",
            (Scope::Local, false) => local_path.as_deref().unwrap_or("Tracr config"),
        };
        let (detail, color) = if busy {
            ("Saving…", Color::Cyan)
        } else if let Some((issue, error)) = issue {
            (issue, if error { Color::Yellow } else { Color::Cyan })
        } else {
            (detail, Color::DarkGray)
        };
        frame.render_widget(
            Paragraph::new(
                detail
                    .lines()
                    .map(crate::browser::safe_text)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .style(Style::default().fg(color))
            .wrap(Wrap { trim: false }),
            rows[3],
        );
        if !busy {
            let buttons = self.buttons();
            let selection = self.focus.checked_sub(Self::FOOTER_FOCUS);
            if compact {
                let rows =
                    Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(rows[4]);
                modal::buttons(frame, rows[0], &buttons[..2], selection.filter(|i| *i < 2));
                modal::buttons(
                    frame,
                    rows[1],
                    &buttons[2..],
                    selection.filter(|i| *i == 2).map(|_| 0),
                );
            } else {
                modal::buttons(frame, rows[4], &buttons, selection);
            }
            let hints = if self.settings.has_override() {
                "Tab select · Ctrl+D use shared · Esc"
            } else if self.feedback.is_some() {
                "Tab select · Ctrl+R reload · Esc"
            } else {
                "Tab select · Esc cancel"
            };
            modal::static_body(frame, rows[5], keys(hints));
        }
    }
}

const fn button<A>(action: A, label: &'static str, enabled: bool, primary: bool) -> Button<A> {
    Button {
        action,
        label,
        enabled,
        primary,
    }
}

const CLEAR: [Button<bool>; 2] = [
    button(false, "Cancel", true, false),
    button(true, "Use shared", true, true),
];

#[derive(Clone, Copy)]
enum Choice {
    Launch,
    Retry,
    Edit,
    Close,
}

fn select<A: Copy, const N: usize>(
    key: KeyEvent,
    buttons: &[Button<A>; N],
    focus: &mut usize,
) -> Option<A> {
    if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) && key.kind == KeyEventKind::Press {
        modal::cycle(focus, &[true; N], key.code == KeyCode::BackTab);
        None
    } else {
        modal::activate(key, buttons, *focus)
    }
}

#[derive(Default)]
struct Scroll {
    focus: usize,
    value: u16,
    limit: Cell<u16>,
    fits: Cell<bool>,
}

enum PreviewDialog<'a> {
    Launch {
        header: Option<(&'a str, Option<&'a str>)>,
    },
    Failure,
}

impl Scroll {
    fn position(&self) -> Position {
        Position {
            focus: self.focus,
            scroll: self.value,
        }
    }

    fn restore(&mut self, position: Position, count: usize) {
        self.focus = position.focus.min(count - 1);
        self.value = position.scroll;
    }

    fn key<const N: usize>(
        &mut self,
        key: KeyEvent,
        buttons: &[Button<Choice>; N],
    ) -> Option<Action> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        if key.code == KeyCode::Esc {
            return Some(Action::Close);
        }
        if !self.fits.get() {
            return None;
        }
        self.value = self.value.min(self.limit.get());
        match key.code {
            KeyCode::Up => self.value = self.value.saturating_sub(1),
            KeyCode::Down => self.value = self.value.saturating_add(1).min(self.limit.get()),
            KeyCode::PageUp => self.value = self.value.saturating_sub(6),
            KeyCode::PageDown => self.value = self.value.saturating_add(6).min(self.limit.get()),
            _ => {
                return select(key, buttons, &mut self.focus).map(|choice| match choice {
                    Choice::Launch => Action::Launch,
                    Choice::Retry => Action::Retry,
                    Choice::Edit => Action::Edit,
                    Choice::Close => Action::Close,
                });
            }
        }
        None
    }

    fn draw(
        &self,
        frame: &mut Frame<'_>,
        dialog: PreviewDialog<'_>,
        layout: impl Fn(u16) -> Paragraph<'static>,
        keys: &dyn Fn(&str) -> String,
    ) {
        let (title, buttons, header) = match dialog {
            PreviewDialog::Launch { header } => (
                "Launch checkout preview?",
                Confirmation::BUTTONS.as_slice(),
                header,
            ),
            PreviewDialog::Failure => ("Preview failed", Failure::BUTTONS.as_slice(), None),
        };
        let branch = header.and_then(|(_, branch)| branch);
        let inner = modal::shell_with_right_title(
            frame,
            title,
            68,
            16,
            branch.map(|branch| (branch, Style::default().fg(crate::git_render::BRANCH_COLOR))),
        );
        let fits = inner.width >= 28 && inner.height >= 7;
        self.fits.set(fits);
        if !fits {
            modal::static_body(frame, inner, keys("Enlarge terminal · Esc close"));
            return;
        }
        let regions = modal::regions(inner);
        let body = if matches!(dialog, PreviewDialog::Launch { .. }) {
            regions.body.union(regions.status).inner(Margin::new(1, 1))
        } else {
            regions.body
        };
        let body = if let Some((name, _)) = header {
            let [header, _, notes] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .areas(body);
            super::review::draw_header(frame, header, name, None);
            notes
        } else {
            body
        };
        self.limit.set(crate::scrollbar::responsive_paragraph(
            frame, body, self.value, layout,
        ));
        if buttons.len() == 3 && inner.width < 43 {
            let row = ratatui::layout::Rect {
                y: regions.actions.y - 1,
                ..regions.actions
            };
            modal::buttons(
                frame,
                row,
                &buttons[..2],
                Some(self.focus).filter(|i| *i < 2),
            );
            modal::buttons(
                frame,
                regions.actions,
                &buttons[2..],
                (self.focus == 2).then_some(0),
            );
        } else {
            modal::buttons(frame, regions.actions, buttons, Some(self.focus));
        }
        let hint = if self.limit.get() > 0 {
            "Tab select · ↑/↓ scroll · Esc"
        } else {
            "Tab select · Esc close"
        };
        modal::static_body(frame, regions.hints, keys(hint));
    }
}

pub(super) struct Confirmation {
    pub recipe: Recipe,
    scroll: Scroll,
}

impl Confirmation {
    const BUTTONS: [Button<Choice>; 2] = [
        button(Choice::Close, "Cancel", true, false),
        button(Choice::Launch, "Launch", true, true),
    ];

    pub fn new(recipe: Recipe) -> Self {
        Self {
            recipe,
            scroll: Scroll {
                focus: 1,
                ..Scroll::default()
            },
        }
    }

    pub(super) fn restore(&mut self, position: Position) {
        self.scroll.restore(position, Self::BUTTONS.len());
    }

    fn key(&mut self, key: KeyEvent) -> Option<Action> {
        self.scroll.key(key, &Self::BUTTONS)
    }

    fn launch_details(&self) -> [Line<'static>; 4] {
        use crate::browser::safe_text;

        let scope = match self.recipe.approval {
            Approval::Shared(..) => "this repository",
            Approval::Override(..) => "this checkout",
        };
        let muted = Style::default().add_modifier(Modifier::DIM);
        [
            Line::styled("Launch details", muted),
            Line::styled(
                format!(
                    "Checkout  {}",
                    safe_text(&self.recipe.root().display().to_string())
                ),
                muted,
            ),
            Line::styled(
                format!(
                    "Command   {}",
                    safe_text(&shell_words::join(&self.recipe.command))
                ),
                muted,
            ),
            Line::styled(
                format!("Launch approves this command for {scope} during this Tracr run."),
                muted,
            ),
        ]
    }

    fn draw(&self, frame: &mut Frame<'_>, keys: &dyn Fn(&str) -> String) {
        let scope = match self.recipe.approval {
            Approval::Shared(..) => {
                "Approve this shared command for this repository during this Tracr run."
            }
            Approval::Override(..) => {
                "Approve this override for this checkout during this Tracr run."
            }
        };
        self.scroll.draw(
            frame,
            PreviewDialog::Launch { header: None },
            |_| {
                modal::wrapped_body(format!(
                    "{}\n\n{}\n\n{scope}",
                    self.recipe.root().display(),
                    shell_words::join(&self.recipe.command)
                ))
            },
            keys,
        );
    }
}

pub(super) struct Failure {
    error: String,
    scroll: Scroll,
}

impl Failure {
    const BUTTONS: [Button<Choice>; 3] = [
        button(Choice::Close, "Close", true, false),
        button(Choice::Edit, "Edit command", true, false),
        button(Choice::Retry, "Retry", true, true),
    ];

    pub fn new(error: String) -> Self {
        Self {
            error,
            scroll: Scroll::default(),
        }
    }

    pub(super) fn restore(&mut self, position: Position) {
        self.scroll.restore(position, Self::BUTTONS.len());
    }

    fn key(&mut self, key: KeyEvent) -> Option<Action> {
        self.scroll.key(key, &Self::BUTTONS)
    }

    fn draw(&self, frame: &mut Frame<'_>, keys: &dyn Fn(&str) -> String) {
        self.scroll.draw(
            frame,
            PreviewDialog::Failure,
            |_| modal::wrapped_body(&self.error),
            keys,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkout_preview::settings::test_checkout;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn launch_confirmation_colors_the_branch_on_the_title_row() {
        let temp = tempfile::tempdir().unwrap();
        let recipe = test_checkout(temp.path()).recipe(Scope::Shared, vec!["demo".into()]);
        let dialog = Dialog::Confirm(Confirmation::new(recipe));
        for (width, branch, shown) in [
            (80, "feature", "feature"),
            (40, "feature/界-long-branch", "feature/…"),
        ] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            terminal
                .draw(|frame| {
                    dialog.draw_review(
                        frame,
                        "Task first",
                        Some(branch),
                        &Review::default(),
                        false,
                        &str::to_owned,
                    )
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let title_row = (0..buffer.area.height)
                .find(|y| {
                    (0..width)
                        .map(|x| buffer[(x, *y)].symbol())
                        .collect::<String>()
                        .contains("Launch checkout preview?")
                })
                .unwrap();
            let branch_label = (0..width)
                .map(|x| &buffer[(x, title_row)])
                .filter(|cell| cell.fg == crate::git_render::BRANCH_COLOR)
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert_eq!(branch_label.trim(), shown);
        }
    }

    #[test]
    fn transferred_draft_requires_reload_after_settings_change_across_repeated_swaps() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("checkout");
        let checkout = test_checkout(&root);
        let mut origin = Editor::new(Settings::read(checkout.clone(), None));
        origin.command = "demo '雪'".into();
        origin.caret = origin.command.len();
        origin.focus = Editor::LAUNCH_FOCUS;
        assert!(origin.arguments().is_ok());

        std::fs::write(root.join(".tracr-preview.toml"), "command = [\"other\"]").unwrap();
        let mut first = Editor::new(Settings::read(checkout.clone(), None));
        first.resume(origin.draft());
        assert!(first.arguments().is_err());

        let mut second = Editor::new(Settings::read(checkout.clone(), None));
        second.resume(first.draft());
        assert!(second.arguments().is_err());
        assert_eq!(second.command, origin.command);
        assert_eq!(second.caret, origin.caret);
        assert_eq!(second.focus, origin.focus);
        second.refresh(Settings::read(checkout, None), false);
        assert_eq!(second.arguments().unwrap(), ["demo", "雪"]);
    }

    #[test]
    fn form_retains_quoted_unicode_draft_and_fits_supported_dimensions() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("a-very-long-checkout-name".repeat(5));
        let checkout = test_checkout(&root);
        let mut editor = Editor::new(Settings::read(checkout, None));
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

        for (width, height) in [(120, 40), (80, 24), (60, 20), (40, 16)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| editor.draw(frame, false, &str::to_owned))
                .unwrap();
            assert!(editor.fits.get());
            let buffer = terminal.backend().buffer();
            assert!((0..height).any(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .contains("Save & launch")
            }));
        }

        editor.paste("demo '雪 with spaces' \"\"");
        assert!(editor.key(key(KeyCode::Enter)).is_none());
        assert_eq!(editor.focus, Editor::LAUNCH_FOCUS);
        let mut tiny = Terminal::new(TestBackend::new(20, 8)).unwrap();
        tiny.draw(|frame| editor.draw(frame, false, &str::to_owned))
            .unwrap();
        assert!(editor.key(key(KeyCode::Enter)).is_none());
        assert!(matches!(editor.key(key(KeyCode::Esc)), Some(Action::Close)));
        let mut regular = Terminal::new(TestBackend::new(80, 24)).unwrap();
        regular
            .draw(|frame| editor.draw(frame, false, &str::to_owned))
            .unwrap();
        assert!(matches!(
            editor.key(key(KeyCode::Enter)),
            Some(Action::Save(Change::Command(Scope::Shared, args), true))
                if args == ["demo", "雪 with spaces", ""]
        ));
    }
}
