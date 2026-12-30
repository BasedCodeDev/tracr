//! Shared reply panel for completed turns and running previews.
use super::markdown::Markdown;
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
    text::{Line, Span, Text},
    widgets::{Block, BorderType, Borders, Padding, Paragraph},
};
use std::cell::{Cell, RefCell};
use tokio::task::JoinHandle;

const STOP: modal::Button<()> = modal::Button {
    action: (),
    label: "Stop preview",
    enabled: true,
    primary: true,
};
const STOP_WIDTH: u16 = STOP.label.len() as u16 + 5;

#[derive(Default)]
enum Summary {
    #[default]
    Pending,
    Loading(JoinHandle<Option<String>>),
    Ready(Option<(String, Markdown)>),
}

#[derive(Default)]
struct Pane {
    area: Cell<Rect>,
    top: u16,
    limit: Cell<u16>,
}

impl Pane {
    fn page(&self) -> i16 {
        self.area.get().height.saturating_sub(1).max(1) as i16
    }

    fn scroll_by(&mut self, amount: i16) {
        let limit = self.limit.get();
        self.top = self.top.min(limit).saturating_add_signed(amount).min(limit);
    }

    fn draw(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        top: u16,
        text: impl Fn(u16) -> Paragraph<'static>,
    ) {
        self.area.set(area);
        self.limit.set(crate::scrollbar::responsive_paragraph(
            frame, area, top, text,
        ));
    }
}

#[derive(Default)]
pub(crate) struct Review {
    summary: Summary,
    stop_area: Cell<Rect>,
    notes: Pane,
    console: Pane,
    output_focused: bool,
    paused_output: RefCell<Option<String>>,
    pub(super) output: String,
}

impl Review {
    fn loaded(notes: Option<String>) -> Summary {
        Summary::Ready(notes.map(|source| {
            let markdown = Markdown::parse(&source);
            (source, markdown)
        }))
    }

    pub(super) fn append_notes(&self, lines: &mut Vec<Line<'static>>, width: u16) {
        match &self.summary {
            Summary::Pending | Summary::Loading(_) => {
                lines.push(Line::raw("Loading review notes…"))
            }
            Summary::Ready(Some((_, reply))) => reply.append_lines(lines, width),
            Summary::Ready(None) => lines.push(Line::raw("No review notes available")),
        }
    }

    fn paragraph(&self, width: u16) -> Paragraph<'static> {
        let mut lines = Vec::new();
        self.append_notes(&mut lines, width);
        modal::wrap_text(Text::from(lines))
    }

    fn output_text(&self) -> Paragraph<'static> {
        let snapshot = self.paused_output.borrow();
        let output = snapshot.as_ref().unwrap_or(&self.output);
        if output.is_empty() {
            modal::wrap_text("Waiting for output…").style(Style::default().fg(Color::DarkGray))
        } else {
            modal::wrap_text(output.clone())
        }
    }

    pub(super) fn is_output(&self, area: Rect) -> bool {
        self.console.area.get() == area
    }

    pub(super) fn scroll_to(&mut self, output: bool, top: u16) {
        self.output_focused = output;
        if output {
            self.console.top = top;
            if top < self.console.limit.get() {
                // Line offsets alone cannot anchor text when the capture buffer rolls over.
                self.paused_output
                    .get_mut()
                    .get_or_insert_with(|| self.output.clone());
            } else {
                *self.paused_output.get_mut() = None;
            }
        } else {
            self.notes.top = top;
        }
    }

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
                self.summary = Self::loaded(task.await.ok().flatten());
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
                KeyCode::F(5) | KeyCode::Enter => {
                    return key.kind == KeyEventKind::Press
                        && key.modifiers == KeyModifiers::NONE
                        && (key.code == KeyCode::F(5) || !self.stop_area.get().is_empty());
                }
                KeyCode::Tab | KeyCode::BackTab if !self.console.area.get().is_empty() => {
                    self.output_focused = !self.output_focused;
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
                let output = self.console.area.get().contains(point);
                if (output || self.notes.area.get().contains(point))
                    && matches!(
                        mouse.kind,
                        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                    )
                {
                    self.output_focused = output;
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
        if self.output_focused {
            self.console.page()
        } else {
            self.notes.page()
        }
    }

    fn scroll_by(&mut self, amount: i16) {
        if self.output_focused {
            if self.paused_output.get_mut().is_none() {
                self.console.top = self.console.limit.get();
            }
            self.console.scroll_by(amount);
            self.scroll_to(true, self.console.top);
        } else {
            self.notes.scroll_by(amount);
        }
    }

    pub fn draw(
        &self,
        frame: &mut Frame<'_>,
        title: &str,
        branch: Option<&str>,
        dismissible: bool,
    ) {
        let Some(footer) = self.draw_panel(frame, title, branch, None, dismissible) else {
            return;
        };
        modal::buttons(frame, footer, &[STOP], Some(0));
        if dismissible && footer.width >= STOP_WIDTH + 10 {
            frame.render_widget(
                Paragraph::new(if footer.width >= STOP_WIDTH + 23 {
                    "Esc hide · Tab switch"
                } else {
                    "Esc hide"
                })
                .style(Style::default().fg(Color::Gray)),
                Rect {
                    width: footer.width - STOP_WIDTH,
                    ..footer
                },
            );
        }
        self.stop_area.set(Rect::new(
            footer.right() - STOP_WIDTH,
            footer.y,
            STOP_WIDTH,
            1,
        ));
    }

    pub(crate) fn draw_panel(
        &self,
        frame: &mut Frame<'_>,
        title: &str,
        branch: Option<&str>,
        finished: Option<Color>,
        dismissible: bool,
    ) -> Option<Rect> {
        let shell = |frame: &mut Frame<'_>, width, height| {
            let (label, icon, color) = match finished {
                Some(color) => ("Finished", " ✓", color),
                None => (
                    "Preview running",
                    " ▶",
                    crate::activity_animation::REVIEWING,
                ),
            };
            modal::shell_titles(
                frame,
                label,
                width,
                height,
                None,
                Some(Span::styled(icon, Style::default().fg(color))),
            )
        };
        self.stop_area.set(Rect::default());
        self.notes.area.set(Rect::default());
        self.console.area.set(Rect::default());

        let viewport = frame.area();
        let width = viewport.width.saturating_sub(4).clamp(1, 84);
        let max_height = if finished.is_none() && viewport.height <= 8 {
            viewport.height.max(1)
        } else {
            viewport.height.saturating_sub(2).clamp(1, 28)
        };
        let compact_width = shell_content_width(width, 0);
        if finished.is_none()
            && max_height >= 4
            && viewport.width >= 16
            && (max_height < 7 || compact_width < STOP_WIDTH)
        {
            let width = viewport.width.min(84);
            let popup = Rect {
                x: viewport.x + (viewport.width - width) / 2,
                width,
                y: viewport.y + (viewport.height - max_height) / 2,
                height: max_height,
            };
            modal::clear_popup(frame, popup);
            let [panes, footer] = Layout::vertical([
                Constraint::Min(4),
                Constraint::Length(u16::from(max_height > 4)),
            ])
            .areas(popup);
            self.draw_panes(frame, panes);
            if footer.width < STOP_WIDTH {
                frame.render_widget(Paragraph::new("F5 stop"), footer);
                return None;
            }
            return (!footer.is_empty()).then_some(footer);
        }
        if compact_width < STOP_WIDTH || max_height < 4 {
            let inner = shell(frame, width, max_height.min(3));
            modal::static_body(
                frame,
                inner,
                if finished.is_some() {
                    "Esc chat · F5 run"
                } else if dismissible {
                    "Esc hide · F5 stop"
                } else {
                    "F5 stop"
                },
            );
            return None;
        }

        let title = title.trim();
        if finished.is_none() && max_height >= 7 {
            let inner = shell(frame, width, max_height);
            let header = u16::from(max_height >= 8 && (!title.is_empty() || branch.is_some()));
            let gap = header * u16::from(max_height >= 14);
            let [_, heading, _, panes, footer] = Layout::vertical([
                Constraint::Length(gap.saturating_sub(modal::shell_padding(width, max_height).top)),
                Constraint::Length(header),
                Constraint::Length(gap),
                Constraint::Min(4),
                Constraint::Length(1),
            ])
            .areas(inner);
            draw_header(
                frame,
                Rect {
                    x: heading.x + 1,
                    width: heading.width.saturating_sub(1),
                    ..heading
                },
                title,
                branch,
            );
            self.draw_panes(frame, panes);
            return Some(footer);
        }

        let title_rows = u16::from((!title.is_empty() || branch.is_some()) && max_height >= 5);
        let title_pad = title_rows * u16::from(max_height >= 14);
        let bordered = compact_width >= 19 && max_height >= 5 + title_rows;
        let vertical_pad = u16::from(bordered && max_height >= 12);
        let panel_rows = 2 * (u16::from(bordered) + vertical_pad);
        let height_at = |height| {
            let pad = modal::shell_padding(width, height);
            let content_width = shell_content_width(width, height);
            let notes_width = if bordered {
                content_width - 3 - panel_padding(content_width)
            } else {
                content_width
            };
            // The shell's top padding counts toward the gap above the title.
            let fixed_rows =
                3 + title_rows + title_pad.max(pad.top) + title_pad + panel_rows + pad.bottom;
            self.paragraph(notes_width)
                .line_count(notes_width)
                .max(1)
                .saturating_add(usize::from(fixed_rows))
                .min(usize::from(max_height)) as u16
        };
        // The shared shell gains padding at larger sizes, changing the wrap width.
        let compact_height = height_at(0);
        let height =
            if modal::shell_padding(width, compact_height) == modal::shell_padding(width, 0) {
                compact_height
            } else {
                height_at(compact_height)
            };
        let inner = shell(frame, width, height);
        let title_top_pad = title_pad.saturating_sub(modal::shell_padding(width, height).top);
        let [_, title_area, _, reply, footer] = Layout::vertical([
            Constraint::Length(title_top_pad),
            Constraint::Length(title_rows),
            Constraint::Length(title_pad),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(inner);

        let title_area = Rect {
            x: title_area.x.saturating_add(1),
            width: title_area.width.saturating_sub(1),
            ..title_area
        };
        draw_header(frame, title_area, title, branch);
        let reply = if bordered {
            let panel = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Color::DarkGray))
                .title(Span::styled(
                    " What to review ",
                    Style::default().fg(Color::Gray),
                ))
                .padding(Padding::new(
                    panel_padding(reply.width),
                    1,
                    vertical_pad,
                    vertical_pad,
                ));
            let body = panel.inner(reply);
            frame.render_widget(panel, reply);
            body
        } else {
            reply
        };
        self.notes
            .draw(frame, reply, self.notes.top, |width| self.paragraph(width));
        Some(footer)
    }

    fn draw_panes(&self, frame: &mut Frame<'_>, area: Rect) {
        let bordered = area.height >= 6 && area.width >= 23;
        let padding = u16::from(area.height >= 14);
        let overhead = if bordered { 2 + 2 * padding } else { 1 };
        let width = if bordered {
            area.width - 3 - panel_padding(area.width)
        } else {
            area.width
        };
        let available = area.height - 2 * overhead;
        let needed =
            |text: Paragraph<'_>| text.line_count(width).clamp(1, available as usize) as u16;
        let notes = needed(self.paragraph(width));
        // Lend spare rows to the longer pane, keeping both bodies visible.
        let half = available.div_ceil(2);
        // A snapshot that now fits has no scrollbar to resume live output with.
        // Recalculate the split using the live tail in this same frame.
        let capacity = available - notes.min(half);
        if self.paused_output.borrow().is_some()
            && self.output_text().line_count(width) <= usize::from(capacity)
        {
            self.paused_output.take();
        }
        let paused = self.paused_output.borrow().is_some();
        let output = needed(self.output_text());
        let rows = if notes < half && output > available - half {
            notes.max(available - output)
        } else if output < available - half && notes > half {
            notes.min(available - output)
        } else {
            half
        };
        let [upper, lower] =
            Layout::vertical([Constraint::Length(rows + overhead), Constraint::Min(0)]).areas(area);
        let mut panel = |rect: Rect, label: &'static str, focused: bool| {
            let color = if focused {
                Color::Cyan
            } else {
                Color::DarkGray
            };
            let mut block = Block::default().title(Span::styled(
                label,
                Style::default().fg(if focused { color } else { Color::Gray }),
            ));
            if bordered {
                block = block
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(color))
                    .padding(Padding::new(panel_padding(rect.width), 1, padding, padding));
            }
            let body = block.inner(rect);
            frame.render_widget(block, rect);
            body
        };
        let notes = panel(upper, " What to review ", !self.output_focused);
        let label = if paused && lower.width >= 27 {
            " Preview output · Paused "
        } else {
            " Preview output "
        };
        let output = panel(lower, label, self.output_focused);
        self.notes
            .draw(frame, notes, self.notes.top, |width| self.paragraph(width));
        let top = if paused { self.console.top } else { u16::MAX };
        self.console
            .draw(frame, output, top, |_| self.output_text());
    }
}

pub(super) fn draw_header(frame: &mut Frame<'_>, area: Rect, title: &str, branch: Option<&str>) {
    use unicode_width::UnicodeWidthStr;
    let width = usize::from(area.width);
    let mut title_width = width;
    if let Some(branch) = branch {
        let reserved = if title.is_empty() { 0 } else { 2 };
        let branch = crate::tui::ellipsize(
            crate::browser::safe_text(branch),
            width.saturating_sub(reserved),
        );
        title_width = width.saturating_sub(branch.width() + 1);
        frame.render_widget(Paragraph::new(branch).right_aligned(), area);
    }
    let title = crate::tui::ellipsize(crate::browser::safe_text(title), title_width);
    frame.render_widget(
        Paragraph::new(title),
        Rect {
            width: title_width as u16,
            ..area
        },
    );
}

fn shell_content_width(width: u16, height: u16) -> u16 {
    let pad = modal::shell_padding(width, height);
    width.saturating_sub(pad.left + pad.right + 2)
}

fn panel_padding(width: u16) -> u16 {
    if width >= 48 { 2 } else { 1 }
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
    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, style::Modifier};

    fn draw(terminal: &mut Terminal<TestBackend>, review: &Review, background: Option<[u8; 3]>) {
        terminal
            .draw(|frame| {
                let bright = Style::default()
                    .fg(Color::LightYellow)
                    .bg(Color::Red)
                    .add_modifier(Modifier::BOLD | Modifier::REVERSED);
                frame.render_widget(Paragraph::new("Codex").style(bright), frame.area());
                modal::draw_overlay(frame, background, None, |frame| {
                    review.draw(frame, "Update review flow", Some("topic"), false);
                });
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
    fn header_fits_the_title_around_the_right_aligned_branch() {
        for (title, branch, expected) in [
            ("Task", Some("fix/a"), "Task   fix/a"),
            ("A long task title", Some("fix/a"), "A lon… fix/a"),
            ("Task", Some("feature/long"), "… feature/l…"),
            ("Task", None, "Task        "),
        ] {
            let mut terminal = Terminal::new(TestBackend::new(12, 1)).unwrap();
            terminal
                .draw(|frame| draw_header(frame, frame.area(), title, branch))
                .unwrap();
            assert_eq!(rows(terminal.backend().buffer()), [expected]);
        }
    }

    #[test]
    fn popup_keeps_the_title_and_reply_above_the_highlighted_stop_button() {
        for (width, height) in [(120, 40), (80, 24), (60, 20), (40, 16)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut review = Review::default();
            review.summary = Review::loaded(Some(format!(
                "# First review line\n\n{}Last review line",
                "Detail\n".repeat(30)
            )));
            draw(&mut terminal, &review, Some([32, 35, 38]));
            let buffer = terminal.backend().buffer();
            let lines = rows(buffer);
            let row = |value| lines.iter().position(|line| line.contains(value)).unwrap();
            let heading = row("▶ Preview running");
            assert!(buffer.content().iter().any(
                |cell| cell.symbol() == "▶" && cell.fg == crate::activity_animation::REVIEWING
            ));
            let session_title = row("Update review flow");
            let reply_title = row("What to review");
            let reply_text = row("First review line");
            let stop = review.stop_area.get();

            assert_eq!(row("topic"), session_title);
            assert!(session_title < reply_title);
            assert!(reply_title < reply_text && reply_text < usize::from(stop.y));
            let screen = lines.join("\n");
            assert_eq!(screen.matches("Update review flow").count(), 1);
            for clutter in [
                "Session details",
                "Checkout",
                "window switcher",
                "Tab select",
            ] {
                assert!(!screen.contains(clutter));
            }
            assert_eq!(session_title, heading + 2);
            assert_eq!(reply_title, session_title + 2);
            let panel_left = lines[reply_title].chars().position(|c| c == '╭').unwrap() as u16;
            assert_eq!(buffer[(panel_left, session_title as u16)].symbol(), " ");
            assert_eq!(buffer[(panel_left + 1, session_title as u16)].symbol(), "U");
            assert!(lines[session_title - 1].trim_matches([' ', '│']).is_empty());
            assert!(lines[session_title + 1].trim_matches([' ', '│']).is_empty());
            assert!(review.notes.limit.get() > 0);
            assert_eq!(buffer[(stop.x, stop.y)].symbol(), ">");
            assert_eq!(buffer[(stop.x, stop.y)].bg, Color::Cyan);
            for key in [
                KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
                KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat),
                KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Release),
            ] {
                assert!(!review.input(Event::Key(key)));
            }
            assert!(review.input(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE
            ))));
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

            review.notes.top = review.notes.limit.get();
            draw(&mut terminal, &review, Some([32, 35, 38]));
            assert!(
                rows(terminal.backend().buffer())
                    .iter()
                    .any(|line| line.contains("Last review line"))
            );
        }
    }

    #[test]
    fn both_preview_dialogs_style_only_the_reply() {
        use crate::checkout_preview::{
            dialogs::{Confirmation, Dialog},
            settings::{Scope, test_checkout},
        };

        let mut review = Review::default();
        review.summary = Review::loaded(Some("# Ready\n\n**Bold** and `code`".into()));
        let temp = tempfile::tempdir().unwrap();
        let recipe = test_checkout(temp.path()).recipe(Scope::Local, vec!["**preview**".into()]);
        let dialog = Dialog::Confirm(Box::new(Confirmation::new(recipe)));
        for running in [false, true] {
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            let render = |terminal: &mut Terminal<TestBackend>, dialog: &Dialog| {
                terminal
                    .draw(|frame| {
                        if running {
                            review.draw(frame, "**Title**", Some("feature"), false);
                        } else {
                            dialog.draw_review(
                                frame,
                                "**Title**",
                                Some("feature"),
                                &review,
                                false,
                                &str::to_owned,
                            );
                        }
                    })
                    .unwrap();
            };
            render(&mut terminal, &dialog);
            let buffer = terminal.backend().buffer();
            let lines = rows(buffer);
            assert!(lines.iter().any(|line| line.contains("**Title**")));
            for (text, modifier, color) in [
                ("Ready", Modifier::BOLD, Color::Reset),
                ("Bold", Modifier::BOLD, Color::Reset),
                ("code", Modifier::empty(), Color::Yellow),
            ] {
                let (y, x) = lines
                    .iter()
                    .enumerate()
                    .find_map(|(y, line)| line.find(text).map(|x| (y, line[..x].chars().count())))
                    .unwrap();
                let cell = &buffer[(x as u16, y as u16)];
                assert_eq!(cell.modifier, modifier, "{text}");
                assert_eq!(cell.fg, color, "{text}");
            }
            assert!(
                !lines
                    .iter()
                    .any(|line| line.contains("# Ready") || line.contains("**Bold**"))
            );
        }

        let mut dialog = dialog;
        review.summary = Review::loaded(Some(
            "First review item.\n\n".to_owned() + &"More context.\n\n".repeat(30),
        ));
        let mut terminal = Terminal::new(TestBackend::new(40, 16)).unwrap();
        let render = |terminal: &mut Terminal<TestBackend>, dialog: &Dialog| {
            terminal
                .draw(|frame| {
                    dialog.draw_review(
                        frame,
                        "Task first",
                        Some("feature"),
                        &review,
                        false,
                        &str::to_owned,
                    )
                })
                .unwrap();
            rows(terminal.backend().buffer()).join("\n")
        };
        let first_page = render(&mut terminal, &dialog);
        assert!(first_page.contains("First review item."));
        assert!(!first_page.contains("Launch details"));
        assert!(first_page.contains(">[ Launch ]"));
        for _ in 0..20 {
            dialog.input(Event::Key(KeyEvent::new(
                KeyCode::PageDown,
                KeyModifiers::NONE,
            )));
        }
        let last_page = render(&mut terminal, &dialog);
        assert!(last_page.contains("**preview**"));
        assert!(last_page.contains(">[ Launch ]"));
    }

    #[test]
    fn running_panes_keep_output_visible_and_scroll_independently() {
        for (width, height) in [
            (80, 24),
            (40, 16),
            (28, 12),
            (40, 7),
            (40, 6),
            (40, 5),
            (40, 4),
        ] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut review = Review::default();
            review.summary = Review::loaded(Some("Reply line\n\n".repeat(40)));
            let render = |terminal: &mut Terminal<TestBackend>, review: &Review| {
                draw(terminal, review, None);
                rows(terminal.backend().buffer()).join("\n")
            };
            let screen = render(&mut terminal, &review);
            for text in [
                "What to review",
                "Reply line",
                "Preview output",
                "Waiting for output…",
            ] {
                assert!(screen.contains(text), "{screen}");
            }
            review.input(Event::Key(KeyCode::Down.into()));
            review.output = "log\n".repeat(40) + "**tail**";
            let screen = render(&mut terminal, &review);
            assert!(screen.contains("**tail**") && !screen.contains("Waiting for output"));
            assert_eq!(review.notes.top, 1);
            assert!(review.notes.area.get().bottom() < review.console.area.get().y);
            review.input(Event::Key(KeyCode::Tab.into()));
            review.input(Event::Key(KeyCode::Up.into()));
            review.output.push_str("\nlatest");
            let screen = render(&mut terminal, &review);
            assert!(!screen.contains("**tail**") && !screen.contains("latest"));
            let area = review.console.area.get();
            review.input(Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: area.x,
                row: area.y,
                modifiers: KeyModifiers::NONE,
            }));
            review.output.push_str("\nfollowing");
            assert!(render(&mut terminal, &review).contains("following"));
            assert_eq!(review.notes.top, 1);
            review.input(Event::Key(KeyEvent::new(
                KeyCode::BackTab,
                KeyModifiers::SHIFT,
            )));
            review.input(Event::Key(KeyCode::Up.into()));
            assert_eq!(review.notes.top, 0);
        }
    }

    #[test]
    fn growing_pane_resumes_live_output_when_the_snapshot_fits() {
        let mut terminal = Terminal::new(TestBackend::new(80, 7)).unwrap();
        let mut review = Review::default();
        review.output = "first\nsecond\nthird\nfourth".into();
        draw(&mut terminal, &review, None);
        review.scroll_to(true, 0);
        review.output = "live\n".repeat(40) + "latest";
        terminal.backend_mut().resize(80, 12);
        draw(&mut terminal, &review, None);
        let screen = rows(terminal.backend().buffer()).join("\n");
        assert!(screen.contains("Paused") && screen.contains("first"));
        terminal.backend_mut().resize(80, 28);
        draw(&mut terminal, &review, None);
        let screen = rows(terminal.backend().buffer()).join("\n");
        assert!(screen.contains("latest") && !screen.contains("Paused"));
        assert!(review.console.limit.get() > 0);
    }

    #[test]
    fn narrow_preview_keeps_both_panes_across_shell_thresholds() {
        let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();
        let mut review = Review::default();
        review.output = "live".into();
        for (width, height) in [(20, 6), (20, 7), (20, 24), (16, 8), (40, 24)] {
            terminal.backend_mut().resize(width, height);
            draw(&mut terminal, &review, None);
            let screen = rows(terminal.backend().buffer()).join("\n");
            for label in ["What to review", "Preview output", "live"] {
                assert!(screen.contains(label), "{screen}");
            }
        }
    }

    #[test]
    fn paused_output_survives_capture_rollover_until_scrolled_to_bottom() {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut review = Review::default();
        review.output = "original line\n".repeat(40);
        draw(&mut terminal, &review, None);
        review.scroll_to(true, 3);
        // Replace the entire captured tail while the user is reading older lines.
        review.output = "replacement line\n".repeat(40);
        review.input(Event::Key(KeyCode::Up.into()));
        draw(&mut terminal, &review, None);
        let screen = rows(terminal.backend().buffer()).join("\n");
        assert!(screen.contains("original line") && screen.contains("Paused"));
        assert!(!screen.contains("replacement line"));
        review.scroll_to(true, review.console.limit.get());
        draw(&mut terminal, &review, None);
        let screen = rows(terminal.backend().buffer()).join("\n");
        assert!(screen.contains("replacement line"));
        assert!(!screen.contains("original line") && !screen.contains("Paused"));
    }

    #[test]
    fn finished_short_notes_use_only_the_rows_they_need() {
        for (width, height, popup_rows) in [(120, 40, 11), (80, 24, 11), (40, 16, 11), (40, 12, 7)]
        {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut review = Review::default();
            for (summary, text) in [
                (Summary::Pending, "Loading review notes"),
                (Summary::Ready(None), "No review notes available"),
                (
                    Review::loaded(Some("Check the Save button.".into())),
                    "Check the Save button.",
                ),
            ] {
                review.summary = summary;
                terminal
                    .draw(|frame| {
                        review.draw_panel(frame, "Title", None, Some(Color::Green), true);
                    })
                    .unwrap();
                let lines = rows(terminal.backend().buffer());
                let title = lines
                    .iter()
                    .position(|line| line.contains("Finished"))
                    .unwrap();
                assert_eq!(
                    lines.iter().rposition(|line| line.contains("╰")).unwrap() + 1 - title,
                    popup_rows
                );
                let note = lines.iter().position(|line| line.contains(text)).unwrap();
                if popup_rows == 11 {
                    assert!(lines[note - 1].trim_matches([' ', '│']).is_empty());
                    assert!(lines[note + 1].trim_matches([' ', '│']).is_empty());
                }
                assert_eq!(review.notes.limit.get(), 0);
            }

            review.summary = Review::loaded(Some(
                "Check the Save button at the bottom of the preview. FINISH".into(),
            ));
            terminal
                .draw(|frame| {
                    review.draw_panel(frame, "Title", None, Some(Color::Green), true);
                })
                .unwrap();
            assert_eq!(
                review.notes.area.get().height,
                if width == 40 { 3 } else { 1 }
            );
            assert!(
                rows(terminal.backend().buffer())
                    .iter()
                    .any(|line| line.contains("FINISH"))
            );
            assert_eq!(review.notes.limit.get(), 0);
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
            draw(&mut terminal, &review, background);
            let buffer = terminal.backend().buffer();
            let agent = &buffer[(0, 0)];
            assert_eq!(agent.symbol(), "C");
            assert_eq!(
                (agent.fg, agent.bg, agent.modifier),
                (foreground, Color::Reset, modifier)
            );
            let stop = review.stop_area.get();
            let button = &buffer[(stop.x + 2, stop.y)];
            assert_eq!(button.bg, Color::Cyan);
            assert_eq!(button.fg, Color::Black);
            assert!(button.modifier.contains(Modifier::BOLD));
            assert!(!button.modifier.contains(Modifier::DIM));
        }
    }

    #[test]
    fn small_dialogue_keeps_f5_available() {
        let mut review = Review::default();
        for (width, height, control) in [(28, 12, ">[ Stop preview ]"), (16, 8, "F5 stop")] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            draw(&mut terminal, &review, None);
            let lines = rows(terminal.backend().buffer());
            assert!(lines.iter().any(|line| line.contains(control)));
            assert!(!lines.iter().any(|line| line.contains("Session details")));
            assert!(review.input(Event::Key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE))));
        }
    }
}
