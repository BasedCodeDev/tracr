//! The overlay owns input and history for one running preview.
use crate::{
    browser::{Browser, SourceSpec},
    domain::SessionKey,
    modal,
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::Line,
    widgets::Paragraph,
};
use std::{cell::Cell, path::Path};
use tokio::task::JoinHandle;
use unicode_width::UnicodeWidthStr;

const STOP: modal::Button<()> = modal::Button {
    action: (),
    label: "Stop preview",
    enabled: true,
    primary: true,
};

#[derive(Default)]
enum Summary {
    #[default]
    Pending,
    Loading(JoinHandle<Option<String>>),
    Ready(Option<String>),
}

#[derive(Default)]
pub(super) struct Review {
    summary: Summary,
    stop_focused: bool,
    stop_area: Cell<Rect>,
    summary_area: Cell<Rect>,
    scroll: u16,
    scroll_limit: Cell<u16>,
}

impl Review {
    pub async fn poll(&mut self, browser: &Browser, key: Option<&SessionKey>) -> bool {
        match &self.summary {
            Summary::Pending => {
                let source = key.filter(|key| key.provider.0 == "codex").and_then(|key| {
                    browser
                        .specs
                        .iter()
                        .find(|spec| spec.creation_source_id() == Some(&key.source_id))
                });
                self.summary = match (key, source) {
                    (Some(key), Some(SourceSpec::Codex { binary, source })) => {
                        let (binary, source, thread) =
                            (binary.clone(), source.clone(), key.native_id.clone());
                        Summary::Loading(tokio::spawn(async move {
                            crate::providers::codex::review_reply(&binary, &source, &thread).await
                        }))
                    }
                    _ => Summary::Ready(None),
                };
                true
            }
            Summary::Loading(task) if task.is_finished() => {
                let Summary::Loading(task) = std::mem::take(&mut self.summary) else {
                    unreachable!("finished history lookup owns its task");
                };
                self.summary = Summary::Ready(task.await.ok().flatten());
                true
            }
            _ => false,
        }
    }

    pub fn stop_loading(&mut self) {
        if let Summary::Loading(task) = &self.summary {
            task.abort();
            self.summary = Summary::Ready(None);
        }
    }

    /// Return true only for an explicit request to stop.
    pub fn input(&mut self, event: Event) -> bool {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::F(5) => {
                    return key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::NONE;
                }
                KeyCode::Tab | KeyCode::BackTab
                    if key.kind == KeyEventKind::Press && !self.stop_area.get().is_empty() =>
                {
                    self.stop_focused = !self.stop_focused;
                }
                KeyCode::Enter | KeyCode::Char(' ')
                    if self.stop_focused && !self.stop_area.get().is_empty() =>
                {
                    return modal::activate(key, &[STOP], 0).is_some();
                }
                KeyCode::Up => self.scroll_by(-1),
                KeyCode::Down => self.scroll_by(1),
                KeyCode::PageUp => self.scroll_by(-self.page()),
                KeyCode::PageDown => self.scroll_by(self.page()),
                _ => {}
            },
            Event::Mouse(mouse) => {
                let point = (mouse.column, mouse.row).into();
                if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                    return self.stop_area.get().contains(point);
                }
                if self.summary_area.get().contains(point) {
                    match mouse.kind {
                        MouseEventKind::ScrollUp => self.scroll_by(-3),
                        MouseEventKind::ScrollDown => self.scroll_by(3),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        false
    }

    fn page(&self) -> i16 {
        self.summary_area.get().height.saturating_sub(1).max(1) as i16
    }

    fn scroll_by(&mut self, amount: i16) {
        self.scroll = self
            .scroll
            .min(self.scroll_limit.get())
            .saturating_add_signed(amount)
            .min(self.scroll_limit.get());
    }

    pub fn draw(&self, frame: &mut Frame<'_>, title: &str, checkout: &Path, stopping: bool) {
        let heading = if stopping {
            "Stopping preview…"
        } else {
            "Preview running"
        };
        let inner = modal::shell(frame, heading, 76, 18);
        self.stop_area.set(Rect::default());
        self.summary_area.set(Rect::default());
        if inner.width < 22 || inner.height < 9 {
            if !stopping {
                modal::static_body(frame, inner, "F5 stop");
            }
            return;
        }
        let regions = modal::regions(inner);
        let body = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(regions.body);
        let terminal_title = crate::browser::safe_text(title);
        frame.render_widget(
            Paragraph::new(format!("Session  {terminal_title}")),
            body[0],
        );
        let mut path = crate::browser::safe_text(&checkout.display().to_string());
        if path.width() > usize::from(body[1].width.saturating_sub(10))
            && let Some(name) = checkout.file_name()
        {
            path = format!("…/{}", crate::browser::safe_text(&name.to_string_lossy()));
        }
        frame.render_widget(
            Paragraph::new(format!("Checkout  {path}")).style(Style::default().fg(Color::Gray)),
            body[1],
        );
        if !stopping {
            let (label, reply) = match &self.summary {
                Summary::Pending | Summary::Loading(_) => ("Loading latest completed reply…", None),
                Summary::Ready(Some(reply)) => ("Latest completed reply", Some(reply.as_str())),
                Summary::Ready(None) => ("No review summary available", None),
            };
            frame.render_widget(
                Paragraph::new(Line::styled(label, Style::default().fg(Color::Cyan))),
                body[2],
            );
            if let Some(reply) = reply {
                self.summary_area.set(body[3]);
                self.scroll_limit
                    .set(modal::body(frame, body[3], reply, self.scroll));
            }
            let hint = if regions.status.width >= 45 {
                "Use your window switcher to return to the preview."
            } else {
                "Switch to the preview window."
            };
            modal::static_body(frame, regions.status, hint);
            modal::buttons(
                frame,
                regions.actions,
                &[STOP],
                self.stop_focused.then_some(0),
            );
            let width = STOP.label.len() as u16 + 4 + u16::from(self.stop_focused);
            self.stop_area.set(Rect::new(
                regions.actions.right() - width,
                regions.actions.y,
                width,
                regions.actions.height,
            ));
            modal::static_body(
                frame,
                regions.hints,
                if self.scroll_limit.get() > 0 && regions.hints.width >= 36 {
                    "F5 stop · Tab select · ↑/↓ scroll"
                } else {
                    "F5 stop · Tab select"
                },
            );
        }
    }
}

impl Drop for Review {
    fn drop(&mut self) {
        self.stop_loading();
    }
}
