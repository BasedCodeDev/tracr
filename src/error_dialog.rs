//! Shared copyable, scrollable error presentation; operation reports are supplied by callers.
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{
    Frame,
    widgets::{Clear, Paragraph, Wrap},
};
use std::cell::Cell;

use crate::modal::Button;

#[derive(Clone, Copy)]
pub enum Event {
    None,
    Copy,
    Close,
    FollowUp,
    DismissProjectPrompt,
}
pub struct ErrorDialog {
    pub title: String,
    pub summary: String,
    body: String,
    information: bool,
    follow_up: Option<&'static str>,
    pub(crate) retry_worktree_session: Option<(std::path::PathBuf, usize)>,
    pub(crate) project_startup: Option<crate::workspace::ProjectSetup>,
    pub(crate) shared_transcript: Option<crate::project_transcripts::Record>,
    content: Option<crate::info_content::Information>,
    pub scroll: u16,
    pub button_focus: usize,
    pub scroll_limit: Cell<u16>,
    pub copy_status: Option<String>,
    pub copy_task: Option<tokio::task::JoinHandle<Result<(), String>>>,
}
impl ErrorDialog {
    pub fn new(
        title: impl Into<String>,
        summary: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            title: title.into(),
            summary: summary.into(),
            body: body.into(),
            information: false,
            follow_up: None,
            retry_worktree_session: None,
            project_startup: None,
            shared_transcript: None,
            content: None,
            scroll: 0,
            button_focus: 1,
            scroll_limit: Cell::new(0),
            copy_status: None,
            copy_task: None,
        }
    }
    pub fn information(title: impl Into<String>, body: impl Into<String>) -> Self {
        let mut dialog = Self::new(title, "", body);
        dialog.information = true;
        dialog
    }
    pub(crate) fn set_follow_up(&mut self, label: &'static str) {
        self.follow_up = Some(label);
    }

    fn buttons(&self) -> Vec<Button<Event>> {
        if self.project_startup.is_some() {
            return vec![
                Button {
                    action: Event::Close,
                    label: "Not now",
                    enabled: true,
                    primary: false,
                },
                Button {
                    action: Event::FollowUp,
                    label: "Create project",
                    enabled: true,
                    primary: true,
                },
                Button {
                    action: Event::DismissProjectPrompt,
                    label: "Don’t ask again",
                    enabled: true,
                    primary: false,
                },
            ];
        }
        let mut buttons = vec![
            Button {
                action: Event::Copy,
                label: match (self.follow_up, self.information) {
                    (Some(_), _) => crate::modal::COPY_LABEL,
                    (None, true) => crate::modal::COPY_INFORMATION_LABEL,
                    (None, false) => crate::modal::COPY_MESSAGE_LABEL,
                },
                enabled: self.copy_task.is_none(),
                primary: false,
            },
            Button {
                action: Event::Close,
                label: "Close",
                enabled: true,
                primary: self.follow_up.is_none(),
            },
        ];
        if let Some(label) = self.follow_up {
            buttons.push(Button {
                action: Event::FollowUp,
                label,
                enabled: true,
                primary: true,
            });
        }
        buttons
    }

    pub fn set_body(&mut self, body: String) {
        self.body = body;
    }
    pub fn set_information(&mut self, content: crate::info_content::Information) {
        self.content = Some(content);
    }
    pub fn report(&self) -> String {
        format!(
            "{}\n\n{}",
            self.title,
            self.content
                .as_ref()
                .map_or_else(|| self.body.clone(), |content| content.report())
        )
    }
    pub fn key(&mut self, key: KeyEvent) -> Event {
        if key.kind == KeyEventKind::Release {
            return Event::None;
        }
        self.scroll = self.scroll.min(self.scroll_limit.get());
        match key.code {
            KeyCode::Char('c') if self.project_startup.is_none() && self.copy_task.is_none() => {
                return Event::Copy;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                let enabled = self
                    .buttons()
                    .iter()
                    .map(|button| button.enabled)
                    .collect::<Vec<_>>();
                crate::modal::cycle(
                    &mut self.button_focus,
                    &enabled,
                    key.code == KeyCode::BackTab,
                );
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                return crate::modal::activate(key, &self.buttons(), self.button_focus)
                    .unwrap_or(Event::None);
            }
            KeyCode::Esc => return Event::Close,
            KeyCode::Char('i') if self.information => return Event::Close,
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down => {
                self.scroll = self.scroll.saturating_add(1).min(self.scroll_limit.get())
            }
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_add(10).min(self.scroll_limit.get())
            }
            KeyCode::Home => self.scroll = 0,
            KeyCode::End => self.scroll = self.scroll_limit.get(),
            _ => {}
        }
        Event::None
    }
    pub fn start_copy(&mut self) {
        if self.copy_task.is_none() {
            self.copy_status = Some("Copying message…".into());
            if !self.information {
                self.scroll = 0;
            }
            self.copy_task = Some(tokio::spawn(crate::clipboard::copy(self.report())));
        }
    }
    pub async fn tick(&mut self) {
        if self.copy_task.as_ref().is_some_and(|t| t.is_finished()) {
            let result = self.copy_task.take().expect("finished copy").await;
            self.copy_status = Some(match result {
                Ok(Ok(())) => "Message copied".into(),
                Ok(Err(e)) => e,
                Err(e) => format!("Copy failed: {e}"),
            });
            if !self.information {
                self.scroll = 0;
            }
        }
    }
    pub fn draw(&self, frame: &mut Frame<'_>) {
        self.draw_with_animation(frame, None, &str::to_owned);
    }

    pub(crate) fn draw_with_animation(
        &self,
        frame: &mut Frame<'_>,
        animation: Option<&crate::activity_animation::ActivityAnimation>,
        hint: &dyn Fn(&str) -> String,
    ) {
        self.draw_with_body(
            frame,
            hint,
            if self.information { 80 } else { 76 },
            None,
            |frame, body| {
                if let Some(content) = &self.content {
                    self.scroll_limit.set(content.draw_with_animation(
                        frame,
                        body,
                        self.scroll,
                        animation,
                    ));
                } else {
                    let text = if self.summary.is_empty() {
                        self.body.clone()
                    } else {
                        format!("{}\n\n{}", self.summary, self.body)
                    };
                    self.scroll_limit
                        .set(crate::modal::body(frame, body, text, self.scroll));
                }
            },
        );
    }

    pub(crate) fn draw_with_body(
        &self,
        frame: &mut Frame<'_>,
        hint: &dyn Fn(&str) -> String,
        width: u16,
        left_title: Option<&str>,
        draw_body: impl FnOnce(&mut Frame<'_>, ratatui::layout::Rect),
    ) {
        let area = frame.area();
        if area.width < 12 || area.height < 4 {
            frame.render_widget(Clear, area);
            frame.render_widget(Paragraph::new("tracr: enlarge terminal"), area);
            return;
        }
        let inner = crate::modal::shell_with_right_title(
            frame,
            left_title.unwrap_or(&self.title),
            width,
            if self.information { 28 } else { 24 },
            left_title.map(|_| (self.title.as_str(), ratatui::style::Style::default())),
        );
        let regions = crate::modal::regions(inner);
        draw_body(frame, regions.body);
        frame.render_widget(
            Paragraph::new(self.copy_status.as_deref().unwrap_or("")).wrap(Wrap { trim: false }),
            regions.status,
        );
        let mut buttons = self.buttons();
        let actions_width = 2 * (buttons.len() - 1)
            + buttons
                .iter()
                .enumerate()
                .map(|(i, b)| b.width(i == self.button_focus))
                .sum::<usize>();
        // Use the compact label when the icon and its space are what made the row overflow.
        if self.project_startup.is_none()
            && (actions_width - 2..actions_width).contains(&usize::from(regions.actions.width))
        {
            buttons[0].label = crate::modal::COPY_ICON;
        }
        crate::modal::buttons(frame, regions.actions, &buttons, Some(self.button_focus));
        frame.render_widget(
            Paragraph::new(hint(if self.project_startup.is_some() {
                "Tab selects · Enter activates · Esc closes"
            } else if inner.width < 32 {
                "Esc close · c Copy"
            } else if inner.width < 50 {
                "c Copy message · Esc close"
            } else if self.follow_up.is_some() {
                "Tab selects · Enter activates · Esc closes · c copies"
            } else if self.information {
                "c Copy · Enter activate · Esc close · ↑/↓ scroll"
            } else {
                "c Copy message · Enter activate · Esc close · ↑/↓ scroll"
            })),
            regions.hints,
        );
    }
}
impl Drop for ErrorDialog {
    fn drop(&mut self) {
        if let Some(task) = self.copy_task.take() {
            task.abort();
        }
    }
}
