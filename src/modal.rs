//! Shared backdrop, presentation, and keyboard primitives. Workflow actions stay with the caller.
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr;

pub struct Regions {
    pub body: Rect,
    pub status: Rect,
    pub actions: Rect,
    pub hints: Rect,
}
pub(crate) fn draw_overlay(
    frame: &mut Frame<'_>,
    background: Option<[u8; 3]>,
    animation: Option<&crate::activity_animation::ActivityAnimation>,
    draw_modal: impl FnOnce(&mut Frame<'_>),
) {
    if let Some(animation) = animation {
        animation.cover(frame.area());
    }
    let (foreground, dim) = background.map_or((Color::DarkGray, Modifier::DIM), |[r, g, b]| {
        // Move a short distance away from the terminal background on both light and dark themes.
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
    draw_modal(frame);
}

pub(crate) fn clear_popup(frame: &mut Frame<'_>, popup: Rect) {
    let area = frame.area();
    let popup = popup.intersection(area);
    control(popup, Control::Bounds);
    if !popup.is_empty() && popup.x > area.x {
        let buffer = frame.buffer_mut();
        for y in popup.top()..popup.bottom() {
            // A wide glyph immediately outside the popup can consume its first column.
            let cell = &mut buffer[(popup.x - 1, y)];
            if cell.symbol().width() > 1 {
                cell.set_symbol(" ");
            }
        }
    }
    frame.render_widget(Clear, popup);
}

pub fn shell(frame: &mut Frame<'_>, title: &str, width: u16, height: u16) -> Rect {
    shell_with_right_title(frame, title, width, height, None)
}

pub(crate) fn shell_with_right_title(
    frame: &mut Frame<'_>,
    title: &str,
    width: u16,
    height: u16,
    right_title: Option<(&str, Style)>,
) -> Rect {
    shell_titles(frame, title, width, height, right_title, None)
}

pub(crate) fn shell_titles(
    frame: &mut Frame<'_>,
    title: &str,
    width: u16,
    height: u16,
    right_title: Option<(&str, Style)>,
    icon: Option<Span<'static>>,
) -> Rect {
    let area = frame.area();
    let margin_x = if area.width > width + 4 { 2 } else { 0 };
    let margin_y = if area.height > height + 2 { 1 } else { 0 };
    let width = width.min(area.width.saturating_sub(margin_x * 2));
    let height = height.min(area.height.saturating_sub(margin_y * 2));
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    clear_popup(frame, popup);
    let padding = shell_padding(width, height);
    let mut title = Line::from(format!(" {} ", crate::browser::safe_text(title)));
    if let Some(icon) = icon {
        title.spans.insert(0, icon);
    }
    // Leave both corners, padding around the right title, and a border cell between titles.
    let right_width = usize::from(width).saturating_sub(title.width() + 5);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::Cyan))
        .title(title)
        .padding(padding);
    if let Some((right_title, style)) = right_title {
        let text = crate::tui::ellipsize(crate::browser::safe_text(right_title), right_width);
        if !text.is_empty() {
            block = block
                .title_top(Line::from(Span::styled(format!(" {text} "), style)).right_aligned());
        }
    }
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    inner
}
pub(crate) fn shell_padding(width: u16, height: u16) -> Padding {
    if width >= 60 && height >= 20 {
        Padding::new(2, 2, 1, 1)
    } else if width >= 24 {
        Padding::horizontal(1)
    } else {
        Padding::ZERO
    }
}

pub fn regions(inner: Rect) -> Regions {
    let parts = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);
    Regions {
        body: parts[0],
        status: parts[1],
        actions: parts[2],
        hints: parts[3],
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Control {
    WorkingChange(crate::tui::working_changes::RowKey),
    Button(usize, &'static str),
    Field(usize, usize),
    DeepSearch,
    PathView(bool),
    Bounds,
    Scroll(crate::scrollbar::Metrics),
}

// Legacy dialog renderers share these widgets without owning the TUI router.
// Collect only while drawing the foreground dialog on this thread.
thread_local! {
    static CONTROLS: std::cell::RefCell<Option<Vec<(Rect,Control)>>> = const {std::cell::RefCell::new(None)};
}
pub(crate) fn collect_controls(draw: impl FnOnce()) -> Vec<(Rect, Control)> {
    CONTROLS.with(|slot| {
        let prior = slot.replace(Some(Vec::new()));
        draw();
        slot.replace(prior).unwrap_or_default()
    })
}
pub(crate) fn control(area: Rect, control: Control) {
    CONTROLS.with_borrow_mut(|items| {
        if let Some(items) = items
            && !area.is_empty()
        {
            items.push((area, control));
        }
    });
}

#[derive(Clone, Copy)]
pub struct Button<A> {
    pub action: A,
    pub label: &'static str,
    pub enabled: bool,
    pub primary: bool,
}

pub(crate) const COPY_ICON: &str = "⧉";
pub(crate) const COPY_LABEL: &str = "⧉ Copy";
pub(crate) const COPY_INFORMATION_LABEL: &str = "⧉ Copy information";
pub(crate) const COPY_MESSAGE_LABEL: &str = "⧉ Copy message";

impl<A> Button<A> {
    pub(crate) fn width(&self, selected: bool) -> usize {
        self.label.width() + 4 + usize::from(selected && self.enabled)
    }

    pub(crate) fn span(&self, selected: bool) -> Span<'static> {
        self.labeled_span(selected, self.label)
    }

    pub(crate) fn labeled_span(&self, selected: bool, label: &str) -> Span<'static> {
        let focused = selected && self.enabled;
        let style = if !self.enabled {
            Style::default().fg(Color::DarkGray)
        } else if focused {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else if self.primary {
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        Span::styled(
            format!("{}[ {} ]", if focused { ">" } else { "" }, label),
            style,
        )
    }
}

pub fn buttons<A: Copy>(
    frame: &mut Frame<'_>,
    area: Rect,
    buttons: &[Button<A>],
    selected: Option<usize>,
) {
    buttons_with_labels(frame, area, buttons, selected, &[]);
}

pub(crate) fn buttons_with_labels<A: Copy>(
    frame: &mut Frame<'_>,
    area: Rect,
    buttons: &[Button<A>],
    selected: Option<usize>,
    labels: &[&str],
) {
    let label = |i: usize| labels.get(i).copied().unwrap_or(buttons[i].label);
    let mut spans = vec![];
    for (i, b) in buttons.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(b.labeled_span(selected == Some(i), label(i)));
    }
    let line = Line::from(spans);
    if line.width() > usize::from(area.width) {
        frame.render_widget(Paragraph::new("Enlarge terminal for actions"), area);
    } else {
        let mut x = area.right() - line.width() as u16;
        for (i, b) in buttons.iter().enumerate() {
            let width =
                (label(i).width() + 4 + usize::from(selected == Some(i) && b.enabled)) as u16;
            if b.enabled {
                control(
                    Rect::new(x, area.y, width, area.height.min(1)),
                    Control::Button(i, b.label),
                );
            }
            x = x.saturating_add(width).saturating_add(2);
        }
        frame.render_widget(Paragraph::new(line).alignment(Alignment::Right), area);
    }
}
pub fn cycle(focus: &mut usize, enabled: &[bool], backwards: bool) {
    if enabled.is_empty() {
        return;
    }
    for _ in 0..enabled.len() {
        *focus = (*focus + if backwards { enabled.len() - 1 } else { 1 }) % enabled.len();
        if enabled[*focus] {
            break;
        }
    }
}
pub fn activate<A: Copy>(key: KeyEvent, buttons: &[Button<A>], selected: usize) -> Option<A> {
    if key.kind != KeyEventKind::Press || !matches!(key.code, KeyCode::Enter | KeyCode::Char(' ')) {
        return None;
    }
    buttons
        .get(selected)
        .filter(|b| b.enabled)
        .map(|b| b.action)
}
pub fn text_field(
    frame: &mut Frame<'_>,
    area: Rect,
    label: &str,
    value: &str,
    caret: usize,
    focused: bool,
    enabled: bool,
) {
    indexed_text_field(frame, area, (0, label), value, caret, focused, enabled);
}
pub(crate) fn indexed_text_field(
    frame: &mut Frame<'_>,
    area: Rect,
    (field, label): (usize, &str),
    value: &str,
    caret: usize,
    focused: bool,
    enabled: bool,
) {
    let style = Style::default().fg(if !enabled {
        Color::DarkGray
    } else if focused {
        Color::Cyan
    } else {
        Color::Gray
    });
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(if focused {
            BorderType::Thick
        } else {
            BorderType::Plain
        })
        .title(format!(" {label} "))
        .border_style(style);
    let inner = block.inner(area);
    let mut caret = caret.min(value.len());
    while !value.is_char_boundary(caret) {
        caret -= 1;
    }
    let mut start = 0;
    while unicode_width::UnicodeWidthStr::width(&value[start..caret])
        >= usize::from(inner.width).max(1)
        && start < caret
    {
        start += value[start..].chars().next().unwrap().len_utf8();
    }
    if enabled && !inner.is_empty() && CONTROLS.with_borrow(Option::is_some) {
        use unicode_segmentation::UnicodeSegmentation;
        let mut chars = value[start..].grapheme_indices(true);
        let mut offset = start;
        let mut end = 0;
        for col in 0..inner.width {
            while usize::from(col) >= end {
                let Some((idx, ch)) = chars.next() else {
                    offset = value.len();
                    break;
                };
                offset = start + idx;
                end += crate::browser::safe_text(ch).width();
            }
            control(
                Rect::new(inner.x + col, inner.y, 1, 1),
                Control::Field(field, offset),
            );
        }
    }
    frame.render_widget(block, area);
    frame.render_widget(
        Paragraph::new(crate::browser::safe_text(&value[start..])),
        inner,
    );
    if focused && enabled && inner.width > 0 && inner.height > 0 {
        frame.set_cursor_position((
            inner.x + unicode_width::UnicodeWidthStr::width(&value[start..caret]) as u16,
            inner.y,
        ));
    }
}
pub fn edit(value: &mut String, caret: &mut usize, key: KeyEvent) -> bool {
    if key.kind == KeyEventKind::Release {
        return false;
    }
    *caret = (*caret).min(value.len());
    while !value.is_char_boundary(*caret) {
        *caret -= 1;
    }
    let previous = value[..*caret].char_indices().last().map_or(0, |(i, _)| i);
    let next = value[*caret..]
        .chars()
        .next()
        .map_or(*caret, |c| *caret + c.len_utf8());
    match key.code {
        KeyCode::Left => *caret = previous,
        KeyCode::Right => *caret = next,
        KeyCode::Home => *caret = 0,
        KeyCode::End => *caret = value.len(),
        KeyCode::Backspace if *caret > 0 => {
            value.replace_range(previous..*caret, "");
            *caret = previous;
            return true;
        }
        KeyCode::Delete if next > *caret => {
            value.replace_range(*caret..next, "");
            return true;
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            value.clear();
            *caret = 0;
            return true;
        }
        KeyCode::Char(c)
            if !c.is_control()
                && !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            value.insert(*caret, c);
            *caret += c.len_utf8();
            return true;
        }
        _ => {}
    }
    false
}
pub(crate) fn body_text(text: impl Into<String>) -> String {
    text.into()
        .split('\n')
        .map(crate::browser::safe_text)
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn wrapped_body(text: impl Into<String>) -> Paragraph<'static> {
    wrap_text(body_text(text))
}

pub(crate) fn wrap_text<'a>(text: impl Into<ratatui::text::Text<'a>>) -> Paragraph<'a> {
    Paragraph::new(text).wrap(Wrap { trim: false })
}

/// Fixed summaries have no navigation and must not advertise scrolling.
pub(crate) fn static_body(frame: &mut Frame<'_>, area: Rect, text: impl Into<String>) {
    frame.render_widget(wrapped_body(text), area);
}

pub fn body(frame: &mut Frame<'_>, area: Rect, text: impl Into<String>, scroll: u16) -> u16 {
    crate::scrollbar::paragraph(frame, area, wrapped_body(text), scroll)
}

/// A fixed review body can be reused across edits to the surrounding form.
pub(crate) struct CachedBody {
    text: String,
    viewport: std::cell::RefCell<Option<BodyViewport>>,
}

struct BodyViewport {
    buffer: Buffer,
    scroll: u16,
    limit: u16,
}

impl CachedBody {
    pub(crate) fn new(text: String) -> Self {
        Self {
            text,
            viewport: Default::default(),
        }
    }

    pub(crate) fn draw(&self, frame: &mut Frame<'_>, area: Rect, scroll: u16) -> u16 {
        let local = Rect::new(0, 0, area.width, area.height);
        let mut cached = self.viewport.borrow_mut();
        if cached.as_ref().is_none_or(|viewport| {
            viewport.buffer.area != local || viewport.scroll != scroll.min(viewport.limit)
        }) {
            let mut buffer = Buffer::empty(local);
            let paragraph =
                Paragraph::new(body_text(self.text.as_str())).wrap(Wrap { trim: false });
            let limit = crate::scrollbar::paragraph_in(&mut buffer, local, paragraph, scroll);
            *cached = Some(BodyViewport {
                buffer,
                limit,
                scroll: scroll.min(limit),
            });
        }
        let viewport = cached.as_ref().expect("rendered viewport");
        let frame_buffer = frame.buffer_mut();
        for y in 0..area.height {
            for x in 0..area.width {
                frame_buffer[(area.x + x, area.y + y)].clone_from(&viewport.buffer[(x, y)]);
            }
        }
        crate::scrollbar::report(area, scroll, viewport.limit);
        viewport.limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_border_clears_a_wide_glyph_crossing_its_left_edge() {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(24, 8)).unwrap();
        terminal
            .draw(|frame| {
                frame.buffer_mut().set_string(5, 3, "界", Style::default());
                draw_overlay(frame, None, None, |frame| {
                    shell(frame, "Modal", 12, 6);
                });
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(5, 3)].symbol(), " ");
        assert_eq!(buffer[(6, 3)].symbol(), "│");
        assert_eq!(buffer[(6, 3)].fg, Color::Cyan);
    }

    #[test]
    fn scrolling_body_keeps_last_line_reachable_and_static_summary_has_no_bar() {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 5)).unwrap();
        let text = (0..100)
            .map(|i| format!("line {i} 界界"))
            .collect::<Vec<_>>()
            .join("\n");
        for scroll in [0, u16::MAX] {
            terminal
                .draw(|frame| {
                    body(frame, frame.area(), &text, scroll);
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(
                buffer[(19, if scroll == 0 { 0 } else { 4 })].fg,
                Color::Rgb(112, 112, 112)
            );
            let rendered: String = buffer.content.iter().map(|c| c.symbol()).collect();
            assert!(rendered.contains(if scroll == 0 { "line 0" } else { "line 99" }));
        }
        terminal
            .draw(|frame| static_body(frame, frame.area(), "one\ntwo"))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(0, 1)].symbol(), "t");
        assert!((0..5).all(|y| terminal.backend().buffer()[(19, y)].symbol() == " "));
    }

    #[test]
    fn cached_body_reuses_the_viewport_and_matches_uncached_scrolling() {
        use ratatui::{Terminal, backend::TestBackend};

        let text = "Wide 界 text with a long path/somewhere and a tab\t\n\nLast line";
        let cached = CachedBody::new(text.into());
        let mut actual = Terminal::new(TestBackend::new(50, 10)).unwrap();
        let mut expected = Terminal::new(TestBackend::new(50, 10)).unwrap();
        let start = Rect::new(1, 1, 22, 2);
        let moved = Rect::new(2, 3, 22, 2);
        let mut previous_cells = None;
        for (area, scroll) in [
            (start, 0),
            (moved, 0),
            (moved, 2),
            (Rect::new(1, 1, 16, 4), 2),
        ] {
            let mut limit = 0;
            actual
                .draw(|frame| limit = cached.draw(frame, area, scroll))
                .unwrap();
            expected
                .draw(|frame| assert_eq!(body(frame, area, text, scroll), limit))
                .unwrap();
            assert_eq!(actual.backend().buffer(), expected.backend().buffer());
            let cells = cached
                .viewport
                .borrow()
                .as_ref()
                .unwrap()
                .buffer
                .content
                .as_ptr();
            if area == moved && scroll == 0 {
                assert_eq!(previous_cells, Some(cells));
            }
            previous_cells = Some(cells);
        }
    }

    #[test]
    fn layouts_keep_actions_inside_and_fields_have_visible_focus() {
        for (width, height) in [(120, 40), (80, 24), (60, 20), (40, 16), (12, 4), (1, 1)] {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    let inner = shell(frame, "Example", 80, 24);
                    let r = regions(inner);
                    for area in [r.body, r.status, r.actions, r.hints] {
                        assert!(area.right() <= width && area.bottom() <= height);
                    }
                    if r.body.height >= 3 {
                        text_field(
                            frame,
                            Rect::new(r.body.x, r.body.y, r.body.width, 3),
                            "Branch",
                            "feature/日本語",
                            17,
                            true,
                            true,
                        );
                    }
                    buttons(
                        frame,
                        r.actions,
                        &[
                            Button {
                                action: (),
                                label: "Cancel",
                                enabled: true,
                                primary: false,
                            },
                            Button {
                                action: (),
                                label: "Review",
                                enabled: true,
                                primary: true,
                            },
                        ],
                        Some(1),
                    );
                })
                .unwrap();
            if width >= 40 {
                let text = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>();
                assert!(text.contains("[ Review ]"));
                assert!(text.contains("Branch"));
            }
        }
    }
    #[test]
    fn editing_is_unicode_safe_and_focus_skips_disabled_actions() {
        let mut value = "a界é".to_owned();
        let mut caret = value.len();
        assert!(edit(
            &mut value,
            &mut caret,
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)
        ));
        assert_eq!(value, "a界");
        edit(
            &mut value,
            &mut caret,
            KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
        );
        assert_eq!(caret, 1);
        assert!(edit(
            &mut value,
            &mut caret,
            KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE)
        ));
        assert_eq!(value, "a");
        let mut focus = 0;
        cycle(&mut focus, &[true, false, true], false);
        assert_eq!(focus, 2);
        cycle(&mut focus, &[true, false, true], true);
        assert_eq!(focus, 0);
        let b = [Button {
            action: 7,
            label: "Run",
            enabled: false,
            primary: true,
        }];
        assert_eq!(
            activate(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &b, 0),
            None
        );
        let b = [Button {
            enabled: true,
            ..b[0]
        }];
        assert_eq!(
            activate(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), &b, 0),
            Some(7)
        );
    }
}
