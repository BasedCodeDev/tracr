//! The overlay owns input and history for one running preview.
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
use std::cell::Cell;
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
pub(super) struct Review {
    summary: Summary,
    stop_area: Cell<Rect>,
    summary_area: Cell<Rect>,
    pub(super) scroll: u16,
    pub(super) output: String,
    scroll_limit: Cell<u16>,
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
        if !self.output.is_empty() {
            lines.push(Line::default());
            lines.push(Line::styled(
                "Preview output",
                Style::default().fg(Color::Gray),
            ));
            lines.extend(self.output.lines().map(|line| Line::raw(line.to_owned())));
        }
        modal::wrap_text(Text::from(lines))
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
        branch: Option<&str>,
        dismissible: bool,
    ) {
        let shell = |frame: &mut Frame<'_>, width, height| {
            modal::shell_titles(
                frame,
                "Preview running",
                width,
                height,
                None,
                Some(Span::styled(
                    " ▶",
                    Style::default().fg(crate::activity_animation::REVIEWING),
                )),
            )
        };
        self.stop_area.set(Rect::default());
        self.summary_area.set(Rect::default());
        self.scroll_limit.set(0);

        let viewport = frame.area();
        let width = viewport.width.saturating_sub(4).clamp(1, 84);
        let max_height = viewport.height.saturating_sub(2).clamp(1, 28);
        let compact_width = shell_content_width(width, 0);
        if compact_width < STOP_WIDTH || max_height < 4 {
            let inner = shell(frame, width, max_height.min(3));
            modal::static_body(
                frame,
                inner,
                if dismissible {
                    "Esc hide · F5 stop"
                } else {
                    "F5 stop"
                },
            );
            return;
        }

        let title = title.trim();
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
        if matches!(self.summary, Summary::Ready(Some(_))) || !self.output.is_empty() {
            self.summary_area.set(reply);
            self.scroll_limit
                .set(crate::scrollbar::responsive_paragraph(
                    frame,
                    reply,
                    self.scroll,
                    |width| self.paragraph(width),
                ));
        } else {
            frame.render_widget(self.paragraph(reply.width), reply);
        }
        modal::buttons(frame, footer, &[STOP], Some(0));
        if dismissible && footer.width >= STOP_WIDTH + 10 {
            frame.render_widget(
                Paragraph::new("Esc hide").style(Style::default().fg(Color::Gray)),
                Rect { width: 8, ..footer },
            );
        }
        self.stop_area.set(Rect::new(
            footer.right() - STOP_WIDTH,
            footer.y,
            STOP_WIDTH,
            1,
        ));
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
            assert!(review.scroll_limit.get() > 0);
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

            review.scroll = review.scroll_limit.get();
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
    fn short_notes_use_only_the_rows_they_need() {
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
                draw(&mut terminal, &review, None);
                let lines = rows(terminal.backend().buffer());
                let title = lines
                    .iter()
                    .position(|line| line.contains("Preview running"))
                    .unwrap();
                assert_eq!(
                    usize::from(review.stop_area.get().y) + 2 - title,
                    popup_rows
                );
                let note = lines.iter().position(|line| line.contains(text)).unwrap();
                if popup_rows == 11 {
                    assert!(lines[note - 1].trim_matches([' ', '│']).is_empty());
                    assert!(lines[note + 1].trim_matches([' ', '│']).is_empty());
                }
                assert_eq!(review.scroll_limit.get(), 0);
            }

            review.summary = Review::loaded(Some(
                "Check the Save button at the bottom of the preview. FINISH".into(),
            ));
            draw(&mut terminal, &review, None);
            assert_eq!(
                review.summary_area.get().height,
                if width == 40 { 3 } else { 1 }
            );
            assert!(
                rows(terminal.backend().buffer())
                    .iter()
                    .any(|line| line.contains("FINISH"))
            );
            assert_eq!(review.scroll_limit.get(), 0);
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
