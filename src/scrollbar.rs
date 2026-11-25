//! Shared visual scrollbars. Metrics are rendered lines, never selected-item indices.
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    widgets::{ListItem, Paragraph, Widget},
};

/// The rightmost column of an unbordered region, alongside its scrolling body.
pub(crate) fn border_track(border: Rect, body: Rect) -> Rect {
    Rect::new(
        border.right().saturating_sub(1),
        body.y,
        u16::from(border.width > 0),
        body.height,
    )
}

/// Keep the outer frame intact. Callers reserve this interior column in their
/// list padding (or reuse existing padding) so the track cannot cover text.
pub(crate) fn inside_border_track(border: Rect, body: Rect) -> Rect {
    Rect::new(
        border.right().saturating_sub(2),
        body.y,
        u16::from(border.width >= 3),
        body.height,
    )
}

/// Reserve a column only when an unbordered body overflows. Callers that wrap
/// text must recalculate its line count at the returned width.
pub(crate) fn content_area(area: Rect, total: usize) -> Rect {
    Rect {
        width: area.width.saturating_sub(u16::from(
            area.width > 1 && total > usize::from(area.height),
        )),
        ..area
    }
}

pub(crate) fn draw(frame: &mut Frame<'_>, track: Rect, total: usize, visible: usize, top: usize) {
    draw_in(frame.buffer_mut(), track, total, visible, top);
}

fn draw_in(buffer: &mut Buffer, track: Rect, total: usize, visible: usize, top: usize) {
    if track.is_empty() || visible == 0 || total <= visible {
        return;
    }
    let metrics = Metrics::new(track, total, visible, top);
    let thumb = metrics.thumb();
    for y in track.y..track.bottom() {
        let color = if thumb.contains(&y) { 112 } else { 56 };
        buffer[(track.x, y)].set_symbol("🮇").set_style(
            Style::default()
                .fg(Color::Rgb(color, color, color))
                .remove_modifier(Modifier::BOLD),
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Metrics {
    pub track: Rect,
    pub max: usize,
    pub page: usize,
    pub top: usize,
}
impl Metrics {
    pub fn new(track: Rect, total: usize, page: usize, top: usize) -> Self {
        let max = total.saturating_sub(page);
        Self {
            track,
            max,
            page,
            top: top.min(max),
        }
    }
    fn length(self) -> usize {
        ((self.track.height as usize * self.page) / self.max.saturating_add(self.page).max(1))
            .clamp(1, self.track.height.max(1) as usize)
    }
    pub fn thumb(self) -> std::ops::Range<u16> {
        let travel = (self.track.height as usize).saturating_sub(self.length());
        let start = self.track.y + ((self.top * travel + self.max / 2) / self.max.max(1)) as u16;
        start..start.saturating_add(self.length() as u16)
    }
    pub fn drag(self, y: u16, grab: u16) -> usize {
        if y < self.track.y {
            return 0;
        }
        if y >= self.track.bottom() {
            return self.max;
        }
        let travel = (self.track.height as usize).saturating_sub(self.length());
        let at = usize::from(y.saturating_sub(self.track.y).saturating_sub(grab)).min(travel);
        if at == usize::from(self.thumb().start - self.track.y) {
            return self.top;
        }
        (at * self.max + travel / 2) / travel.max(1)
    }
}
pub(crate) fn report(area: Rect, top: u16, max: u16) {
    if max > 0 && !area.is_empty() {
        let metrics = Metrics::new(
            border_track(area, area),
            usize::from(max) + usize::from(area.height),
            area.height.into(),
            top.into(),
        );
        crate::modal::control(area, crate::modal::Control::Scroll(metrics));
    }
}
/// Render a wrapped or unwrapped paragraph with a private scrollbar column.
/// Return the clamped maximum for the existing u16 keyboard scroll state.
pub(crate) fn paragraph(frame: &mut Frame<'_>, area: Rect, text: Paragraph<'_>, top: u16) -> u16 {
    let limit = paragraph_in(frame.buffer_mut(), area, text, top);
    report(area, top, limit);
    limit
}

pub(crate) fn paragraph_in(buffer: &mut Buffer, area: Rect, text: Paragraph<'_>, top: u16) -> u16 {
    paragraph_layout(buffer, area, text, top, |text, _| text)
}

/// Rebuild width-dependent content if the scrollbar takes a column.
pub(crate) fn responsive_paragraph(
    frame: &mut Frame<'_>,
    area: Rect,
    top: u16,
    layout: impl Fn(u16) -> Paragraph<'static>,
) -> u16 {
    let limit = paragraph_layout(
        frame.buffer_mut(),
        area,
        layout(area.width),
        top,
        |_, width| layout(width),
    );
    report(area, top, limit);
    limit
}

fn paragraph_layout<'a>(
    buffer: &mut Buffer,
    area: Rect,
    text: Paragraph<'a>,
    top: u16,
    resize: impl FnOnce(Paragraph<'a>, u16) -> Paragraph<'a>,
) -> u16 {
    let full_total = text.line_count(area.width);
    let body = content_area(area, full_total);
    let (text, total) = if body.width == area.width {
        (text, full_total)
    } else {
        let text = resize(text, body.width);
        let total = text.line_count(body.width);
        (text, total)
    };
    let max = total
        .saturating_sub(usize::from(body.height))
        .min(u16::MAX as usize) as u16;
    let top = top.min(max);
    text.scroll((top, 0)).render(body, buffer);
    if body.width < area.width {
        draw_in(
            buffer,
            border_track(area, body),
            total,
            usize::from(body.height),
            usize::from(top),
        );
    }
    max
}

/// Line offsets for variable-height lists, built alongside their rendered items.
pub(crate) struct ListLines(Vec<usize>);
impl ListLines {
    pub(crate) fn new(items: &[ListItem<'_>]) -> Self {
        let mut offsets = Vec::with_capacity(items.len() + 1);
        offsets.push(0);
        for item in items {
            offsets.push(offsets.last().unwrap() + item.height());
        }
        Self(offsets)
    }

    pub(crate) fn item_at(&self, line: usize) -> usize {
        self.0.partition_point(|&at| at <= line).saturating_sub(1)
    }
    pub(crate) fn total(&self) -> usize {
        *self.0.last().unwrap()
    }

    pub(crate) fn top(&self, item: usize) -> usize {
        self.0[item.min(self.0.len() - 1)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend, text::Line, widgets::Wrap};

    #[test]
    #[ignore = "manual large list and wrapped dialog rendering cost"]
    fn large_widget_render_cost() {
        use ratatui::widgets::{List, ListState};
        let rows: Vec<_> = (0..10_000)
            .map(|i| format!("Entry {i}\nmetadata 界界"))
            .collect();
        let text = "A long Unicode paragraph 界界 with enough words to wrap across several lines. "
            .repeat(1_000);
        let mut terminal = Terminal::new(TestBackend::new(160, 40)).unwrap();
        for sample in 0..6 {
            let start = std::time::Instant::now();
            for step in 0..100 {
                terminal
                    .draw(|frame| {
                        let items: Vec<_> =
                            rows.iter().map(|row| ListItem::new(row.as_str())).collect();
                        let lines = ListLines::new(&items);
                        let area = Rect::new(0, 0, 80, 40);
                        let body = content_area(area, lines.total());
                        let mut state = ListState::default().with_selected(Some(5_000 + step));
                        frame.render_stateful_widget(List::new(items), body, &mut state);
                        draw(
                            frame,
                            border_track(area, body),
                            lines.total(),
                            40,
                            lines.top(state.offset()),
                        );
                        paragraph(
                            frame,
                            Rect::new(80, 0, 80, 40),
                            Paragraph::new(text.as_str()).wrap(Wrap { trim: false }),
                            step as u16,
                        );
                    })
                    .unwrap();
            }
            eprintln!(
                "large widgets sample {sample}: {:?} per 100 frames",
                start.elapsed()
            );
        }
    }

    #[test]
    fn thumb_reaches_both_ends_and_disappears_when_content_shrinks() {
        // U+1FB87 fills the right quarter of one cell, leaving the gap by the text.
        assert_eq!(unicode_width::UnicodeWidthStr::width("🮇"), 1);
        let mut terminal = Terminal::new(TestBackend::new(8, 8)).unwrap();
        for height in [1, 2, 6] {
            let track = Rect::new(6, 1, 1, height);
            for (total, visible, top) in [
                (100, 10, 0),
                (100, 10, 45),
                (100, 10, 900),
                (4, 10, 0),
                (0, 0, 0),
            ] {
                terminal
                    .draw(|frame| draw(frame, track, total, visible, top))
                    .unwrap();
                let buffer = terminal.backend().buffer();
                let thumb: Vec<_> = (1..1 + height)
                    .filter(|y| buffer[(6, *y)].fg == Color::Rgb(112, 112, 112))
                    .collect();
                if total > visible {
                    assert!(!thumb.is_empty());
                    for y in 1..1 + height {
                        let cell = &buffer[(6, y)];
                        assert_eq!(cell.symbol(), "🮇");
                        assert!(matches!(
                            cell.fg,
                            Color::Rgb(56, 56, 56) | Color::Rgb(112, 112, 112)
                        ));
                        assert!(!cell.modifier.contains(Modifier::BOLD));
                    }
                    for y in &thumb {
                        assert_eq!(buffer[(6, *y)].symbol(), "🮇");
                    }
                    if top == 0 {
                        assert_eq!(thumb[0], 1);
                    }
                    if top >= total - visible {
                        assert_eq!(*thumb.last().unwrap(), height);
                    }
                } else {
                    assert!(thumb.is_empty());
                }
                assert_eq!(buffer[(6, 0)].symbol(), " ");
                assert_eq!(buffer[(6, 7)].symbol(), " ");
                assert_eq!(buffer[(5, 1)].symbol(), " ");
            }
        }
    }

    #[test]
    fn paragraphs_rewrap_in_the_reserved_column_and_clamp_after_resize() {
        let mut terminal = Terminal::new(TestBackend::new(20, 8)).unwrap();
        let text = "界界界界界界\nabc def ghi jkl\nlast line";
        for width in [12, 6, 2, 1, 0] {
            let area = Rect::new(0, 0, width, 3);
            let mut max = 0;
            terminal
                .draw(|frame| {
                    max = paragraph(
                        frame,
                        area,
                        Paragraph::new(text).wrap(Wrap { trim: false }),
                        u16::MAX,
                    );
                })
                .unwrap();
            let original = Paragraph::new(text).wrap(Wrap { trim: false });
            let body = content_area(area, original.line_count(width));
            assert_eq!(
                usize::from(max),
                original.line_count(body.width).saturating_sub(3)
            );
            if body.width < width {
                assert_eq!(
                    terminal.backend().buffer()[(width - 1, 2)].fg,
                    Color::Rgb(112, 112, 112)
                );
            }
        }
    }

    #[test]
    fn variable_list_metrics_use_lines_including_headers_and_blank_rows() {
        let items = vec![
            ListItem::new("Heading"),
            ListItem::new(vec![Line::from("one"), Line::from("two"), Line::default()]),
            ListItem::new("last"),
        ];
        let lines = ListLines::new(&items);
        assert_eq!(lines.total(), 5);
        assert_eq!(lines.top(0), 0);
        assert_eq!(lines.top(1), 1);
        assert_eq!(lines.top(2), 4);
        assert_eq!(lines.top(99), 5);
    }
}
