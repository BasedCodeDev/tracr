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
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Padding},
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

    pub fn draw(
        &self,
        frame: &mut Frame<'_>,
        title: &str,
        checkout: &Path,
        stopping: bool,
        background: Option<[u8; 3]>,
    ) {
        dim_backdrop(frame, background);
        let heading = if stopping {
            "Stopping preview…"
        } else {
            "Preview running"
        };
        let viewport = frame.area();
        let inner = modal::shell(
            frame,
            heading,
            viewport.width.saturating_sub(4).clamp(1, 84),
            viewport.height.saturating_sub(2).clamp(1, 28),
        );
        self.stop_area.set(Rect::default());
        self.summary_area.set(Rect::default());
        self.scroll_limit.set(0);
        if inner.width < 17 || inner.height < 4 {
            if !stopping {
                modal::static_body(frame, inner, "F5 stop");
            }
            return;
        }
        if inner.width < 30 || inner.height < 11 {
            if !stopping {
                let rows = Layout::vertical([
                    Constraint::Min(1),
                    Constraint::Length(1),
                    Constraint::Length(1),
                ])
                .split(inner);
                modal::static_body(frame, rows[0], "Switch to the preview window.");
                self.draw_stop(frame, rows[1], rows[2]);
            }
            return;
        }

        let horizontal_pad = if inner.width >= 48 { 2 } else { 1 };
        let detail_pad = u16::from(inner.height >= 19);
        let panel_gap = u16::from(inner.height >= 14);
        let footer_gap = u16::from(inner.height >= 17);
        let rows = Layout::vertical([
            Constraint::Length(4 + detail_pad * 2),
            Constraint::Length(panel_gap),
            Constraint::Min(3),
            Constraint::Length(footer_gap),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);

        let details = panel(
            frame,
            rows[0],
            "Session details",
            horizontal_pad,
            detail_pad,
        );
        draw_details(frame, details, title, checkout);
        let reply_pad = u16::from(rows[2].height >= 8);
        let reply = panel(
            frame,
            rows[2],
            "Latest completed reply",
            horizontal_pad,
            reply_pad,
        );
        self.draw_reply(frame, reply);

        if !stopping {
            let full_hint = "Use your window switcher to return to the preview.";
            let hint = if usize::from(rows[4].width) >= full_hint.len() {
                full_hint
            } else {
                "Switch to the preview window."
            };
            modal::static_body(frame, rows[4], hint);
            self.draw_stop(frame, rows[5], rows[6]);
        }
    }

    fn draw_reply(&self, frame: &mut Frame<'_>, area: Rect) {
        match &self.summary {
            Summary::Pending | Summary::Loading(_) => {
                modal::static_body(frame, area, "Loading latest completed reply…");
            }
            Summary::Ready(Some(reply)) => {
                self.summary_area.set(area);
                self.scroll_limit
                    .set(modal::body(frame, area, reply, self.scroll));
            }
            Summary::Ready(None) => {
                modal::static_body(frame, area, "No review summary available");
            }
        }
    }

    fn draw_stop(&self, frame: &mut Frame<'_>, action: Rect, hints: Rect) {
        modal::buttons(frame, action, &[STOP], self.stop_focused.then_some(0));
        let width = STOP.label.len() as u16 + 4 + u16::from(self.stop_focused);
        self.stop_area.set(Rect::new(
            action.right() - width,
            action.y,
            width,
            action.height,
        ));
        let hint = if self.scroll_limit.get() > 0 && hints.width >= 36 {
            "F5 stop · Tab select · ↑/↓ scroll"
        } else if hints.width >= 21 {
            "F5 stop · Tab select"
        } else {
            "F5 stop"
        };
        modal::static_body(frame, hints, hint);
    }
}

fn panel(frame: &mut Frame<'_>, area: Rect, title: &str, xpad: u16, ypad: u16) -> Rect {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(Span::styled(
            format!(" {title} "),
            Style::default().fg(Color::Gray),
        ))
        .padding(Padding::new(xpad, 1, ypad, ypad));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    inner
}

fn draw_details(frame: &mut Frame<'_>, area: Rect, title: &str, checkout: &Path) {
    use ratatui::widgets::Paragraph;

    let mut path = crate::browser::safe_text(&checkout.display().to_string());
    if path.width() > usize::from(area.width.saturating_sub(10))
        && let Some(name) = checkout.file_name()
    {
        path = format!("…/{}", crate::browser::safe_text(&name.to_string_lossy()));
    }
    let label = Style::default().fg(Color::Gray);
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled("Session   ", label),
                Span::raw(crate::browser::safe_text(title)),
            ]),
            Line::from(vec![Span::styled("Checkout  ", label), Span::raw(path)]),
        ]),
        area,
    );
}

fn dim_backdrop(frame: &mut Frame<'_>, background: Option<[u8; 3]>) {
    let (foreground, dim) = background.map_or((Color::DarkGray, Modifier::DIM), |[r, g, b]| {
        // Move a short distance away from the terminal background in either
        // direction, so the same low emphasis works on dark and light themes.
        let light = u32::from(r) * 212 + u32::from(g) * 715 + u32::from(b) * 73 >= 128_000;
        let [r, g, b] = [r, g, b].map(|channel| {
            let channel = u16::from(channel);
            if light {
                (channel * 86 / 100) as u8
            } else {
                (channel + (255 - channel) * 14 / 100) as u8
            }
        });
        (Color::Rgb(r, g, b), Modifier::empty())
    });
    for cell in &mut frame.buffer_mut().content {
        cell.fg = foreground;
        cell.bg = Color::Reset;
        cell.modifier = (cell.modifier & Modifier::HIDDEN) | dim;
    }
}

impl Drop for Review {
    fn drop(&mut self) {
        self.stop_loading();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, MouseEvent};
    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, widgets::Paragraph};

    fn draw(
        terminal: &mut Terminal<TestBackend>,
        review: &Review,
        background: Option<[u8; 3]>,
        stopping: bool,
    ) {
        terminal
            .draw(|frame| {
                let bright = Style::default()
                    .fg(Color::LightYellow)
                    .bg(Color::Red)
                    .add_modifier(Modifier::BOLD | Modifier::REVERSED);
                frame.render_widget(Paragraph::new("Codex").style(bright), frame.area());
                review.draw(
                    frame,
                    "Update review flow",
                    Path::new("/home/example/very-long-project-root/.worktrees/feature"),
                    stopping,
                    background,
                );
            })
            .unwrap();
    }

    fn rows(buffer: &Buffer) -> Vec<String> {
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn panels_keep_the_reply_padded_and_stop_in_the_footer() {
        for (width, height) in [(120, 40), (80, 24), (60, 20), (40, 16)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut review = Review::default();
            review.summary = Summary::Ready(Some(
                "First review line\n".to_owned() + &"Detail\n".repeat(30) + "Last review line",
            ));
            draw(&mut terminal, &review, Some([32, 35, 38]), false);
            let buffer = terminal.backend().buffer();
            let lines = rows(buffer);
            let row = |value| lines.iter().position(|line| line.contains(value)).unwrap();
            let detail_title = row("Session details");
            let detail_text = row("Session   Update review");
            let reply_title = row("Latest completed reply");
            let reply_text = row("First review line");
            let stop = review.stop_area.get();

            assert!(detail_title < detail_text && detail_text < reply_title);
            assert!(reply_title < reply_text && reply_text < usize::from(stop.y));
            if width == 40 {
                assert!(lines[detail_text + 1].contains("Checkout  …/feature"));
            }
            if width == 120 {
                assert!(!lines[detail_title + 1].contains("Session   "));
                assert!(lines[reply_title - 1].trim_matches([' ', '│']).is_empty());
            }
            assert!(review.scroll_limit.get() > 0);
            assert_eq!(buffer[(stop.x, stop.y)].symbol(), "[");
            let click = |x, y| {
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: x,
                    row: y,
                    modifiers: KeyModifiers::NONE,
                })
            };
            assert!(!review.input(click(stop.x - 1, stop.y)));
            assert!(review.input(click(stop.x, stop.y)));

            review.scroll = review.scroll_limit.get();
            draw(&mut terminal, &review, Some([32, 35, 38]), false);
            assert!(
                rows(terminal.backend().buffer())
                    .iter()
                    .any(|line| line.contains("Last review line"))
            );
            draw(&mut terminal, &review, Some([32, 35, 38]), true);
            let stopped = rows(terminal.backend().buffer());
            assert!(stopped.iter().any(|row| row.contains("Stopping preview")));
            assert!(stopped[detail_title].contains("Session details"));
            assert!(review.stop_area.get().is_empty());
        }
    }

    #[test]
    fn backdrop_mutes_agent_cells_without_changing_popup_contrast() {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let review = Review::default();
        for (background, foreground, modifier) in [
            (Some([0, 0, 0]), Color::Rgb(35, 35, 35), Modifier::empty()),
            (
                Some([255, 255, 255]),
                Color::Rgb(219, 219, 219),
                Modifier::empty(),
            ),
            (None, Color::DarkGray, Modifier::DIM),
        ] {
            draw(&mut terminal, &review, background, false);
            let buffer = terminal.backend().buffer();
            let agent = &buffer[(0, 0)];
            assert_eq!(agent.symbol(), "C");
            assert_eq!(
                (agent.fg, agent.bg, agent.modifier),
                (foreground, Color::Reset, modifier)
            );
            let stop = review.stop_area.get();
            let button = &buffer[(stop.x + 2, stop.y)];
            assert_eq!(button.fg, Color::Cyan);
            assert!(button.modifier.contains(Modifier::BOLD));
            assert!(!button.modifier.contains(Modifier::DIM));
        }
    }

    #[test]
    fn small_dialogue_keeps_f5_available() {
        let mut review = Review::default();
        for (width, height) in [(28, 12), (16, 8)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            draw(&mut terminal, &review, None, false);
            let lines = rows(terminal.backend().buffer());
            assert!(lines.iter().any(|line| line.contains("F5 stop")));
            assert!(!lines.iter().any(|line| line.contains("Session details")));
            assert!(review.input(Event::Key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE))));
        }
    }
}
