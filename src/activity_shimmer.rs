//! Paint visible running-activity cells after widgets have laid out their text.
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Color,
    text::Line,
};
use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(crate) type Rgb = [u8; 3];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Palette {
    pub green: Rgb,
    pub background: Rgb,
}

const DELAY: Duration = Duration::from_millis(600);
const SWEEP: Duration = Duration::from_secs(1);
const PERIOD: Duration = Duration::from_millis(1100);
const FRAME: Duration = Duration::from_millis(32);

#[derive(Default)]
pub struct Shimmer {
    palette: Cell<Option<Palette>>,
    started: Cell<Option<Instant>>,
    glyphs: RefCell<Vec<Glyph>>,
}

struct Glyph {
    position: Position,
    center: f64,
    width: f64,
}

impl Shimmer {
    pub(crate) fn set_palette(&self, palette: Option<Palette>) -> bool {
        self.palette.replace(palette) != palette
    }

    pub(crate) fn enabled(&self) -> bool {
        self.palette.get().is_some()
    }

    /// Green spans within an activity renderer already identify the running text.
    /// Offset and width describe the source columns actually visible in this row.
    pub(crate) fn mark(&self, line: &Line<'_>, row: Rect, offset: usize) {
        if !self.enabled() || row.is_empty() {
            return;
        }
        let end = offset.saturating_add(usize::from(row.width));
        let mut column = 0;
        let mut glyphs = self.glyphs.borrow_mut();
        for span in &line.spans {
            let start = column;
            let width = span.width();
            if line.style.patch(span.style).fg != Some(Color::Green)
                || start + width <= offset
                || bidi_sensitive(&span.content)
            {
                column += width;
                continue;
            }
            for grapheme in span.content.graphemes(true) {
                let glyph_width = grapheme.width();
                let next = column + glyph_width;
                if column >= end {
                    return;
                }
                if column >= offset && next <= end && !grapheme.trim().is_empty() && glyph_width > 0
                {
                    glyphs.push(Glyph {
                        position: Position::new(row.x + (column - offset) as u16, row.y),
                        center: (column - start) as f64 + glyph_width as f64 / 2.0,
                        width: width as f64,
                    });
                }
                column = next;
            }
        }
    }

    /// An overlay occludes any registered activity cells beneath its rectangle.
    pub(crate) fn cover(&self, area: Rect) {
        self.glyphs
            .borrow_mut()
            .retain(|glyph| !area.contains(glyph.position));
    }

    pub(crate) fn finish(&self, frame: &mut Frame<'_>, now: Instant) -> Option<Instant> {
        let mut glyphs = self.glyphs.borrow_mut();
        let buffer = frame.buffer_mut();
        glyphs.retain(|glyph| {
            buffer
                .cell(glyph.position)
                .is_some_and(|cell| cell.fg == Color::Green && cell.symbol() != " ")
        });
        let Some(palette) = self.palette.get().filter(|_| !glyphs.is_empty()) else {
            glyphs.clear();
            self.started.set(None);
            return None;
        };

        let start = self.started.get().unwrap_or(now);
        self.started.set(Some(start));
        let elapsed = now.saturating_duration_since(start);
        let phase = phase(elapsed);
        for glyph in glyphs.drain(..) {
            let cell = buffer
                .cell_mut(glyph.position)
                .expect("visible activity cell");
            let background = match cell.bg {
                Color::Rgb(r, g, b) => [r, g, b],
                _ => palette.background,
            };
            cell.fg = sweep_color(palette.green, background, glyph.center, glyph.width, phase);
        }

        let wait = if elapsed < DELAY {
            DELAY - elapsed
        } else if phase < SWEEP {
            FRAME.min(SWEEP - phase)
        } else {
            PERIOD - phase
        };
        Some(now + wait)
    }
}

fn phase(elapsed: Duration) -> Duration {
    let nanos = elapsed.saturating_sub(DELAY).as_nanos() % PERIOD.as_nanos();
    Duration::from_nanos(nanos as u64)
}

fn sweep_color(green: Rgb, background: Rgb, center: f64, width: f64, phase: Duration) -> Color {
    let half_width = (width * 0.1).max(3.0);
    let progress = phase.min(SWEEP).as_secs_f64() / SWEEP.as_secs_f64();
    let position = progress * (width + 2.0 * half_width) - half_width;
    let distance = ((center - position).abs() / half_width).min(1.0);
    let intensity = (1.0 + (std::f64::consts::PI * distance).cos()) / 2.0;
    let alpha = 0.5 + 0.5 * intensity;
    let [r, g, b] = std::array::from_fn(|i| {
        (f64::from(green[i]) * alpha + f64::from(background[i]) * (1.0 - alpha)) as u8
    });
    Color::Rgb(r, g, b)
}

fn bidi_sensitive(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c,
            '\u{0590}'..='\u{08ff}' | '\u{200f}' | '\u{202a}'..='\u{202e}' |
            '\u{2066}'..='\u{2069}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{fefc}' |
            '\u{10800}'..='\u{10fff}' | '\u{1e800}'..='\u{1eeff}'
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend, style::Style, widgets::Paragraph};

    #[test]
    fn sweep_has_a_soft_peak_and_repeats_after_the_pause() {
        let green = [0, 200, 0];
        let background = [200, 200, 200];
        let color = |center, elapsed| sweep_color(green, background, center, 7.0, phase(elapsed));
        let at = Duration::from_millis;
        for elapsed in [0, 599, 1600, 1699] {
            assert_eq!(color(0.5, at(elapsed)), Color::Rgb(100, 200, 100));
        }
        assert_eq!(color(3.5, at(1100)), Color::Rgb(0, 200, 0));
        assert_eq!(color(5.0, at(1100)), Color::Rgb(50, 200, 50));
        assert_ne!(color(0.5, at(850)), color(6.5, at(850)));
        assert_eq!(color(0.5, at(850)), color(6.5, at(1350)));
        assert_eq!(color(0.5, at(850)), color(0.5, at(1950)));
    }

    #[test]
    fn only_visible_complete_glyphs_keep_the_clock_running() {
        let shimmer = Shimmer::default();
        let mut terminal = Terminal::new(TestBackend::new(11, 1)).unwrap();
        let start = Instant::now();
        let green = Style::default().fg(Color::Green);
        let label = Line::styled("e\u{0301}界", green);
        let rtl = Line::styled("שלום", green);
        let mut draw = |elapsed, offset, covered| {
            let mut deadline = None;
            terminal
                .draw(|frame| {
                    let row = Rect::new(0, 0, 3, 1);
                    frame.render_widget(
                        Paragraph::new(label.clone()).scroll((0, offset as u16)),
                        row,
                    );
                    frame.render_widget(Paragraph::new(rtl.clone()), Rect::new(3, 0, 4, 1));
                    frame.render_widget(
                        Paragraph::new(Line::styled("ref", green)),
                        Rect::new(7, 0, 3, 1),
                    );
                    shimmer.mark(&label, row, offset);
                    shimmer.mark(&rtl, Rect::new(3, 0, 4, 1), 0);
                    if covered {
                        shimmer.cover(row);
                    }
                    deadline = shimmer.finish(frame, start + Duration::from_millis(elapsed));
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(3, 0)].fg, Color::Green);
            assert_eq!(buffer[(7, 0)].fg, Color::Green);
            (deadline, buffer[(0, 0)].clone(), buffer[(1, 0)].clone())
        };
        assert_eq!(draw(0, 0, false).1.fg, Color::Green);
        shimmer.set_palette(Some(Palette {
            green: [0, 200, 0],
            background: [0, 0, 0],
        }));
        let (deadline, first, wide) = draw(0, 0, false);
        assert_eq!(deadline, Some(start + DELAY));
        assert_eq!(first.symbol(), "e\u{0301}");
        assert_eq!(wide.symbol(), "界");
        assert_eq!(first.fg, Color::Rgb(0, 100, 0));
        assert_eq!(draw(600, 0, false).0, Some(start + DELAY + FRAME));
        assert_eq!(
            draw(1600, 0, false).0,
            Some(start + Duration::from_millis(1700))
        );
        assert_eq!(
            draw(1700, 0, false).0,
            Some(start + Duration::from_millis(1700) + FRAME)
        );
        assert_eq!(draw(1701, 2, false).0, None);
        assert_eq!(
            draw(1800, 0, false).0,
            Some(start + Duration::from_millis(2400))
        );
        assert_eq!(draw(1900, 0, true).0, None);
    }
}
