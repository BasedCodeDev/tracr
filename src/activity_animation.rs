//! Animate visible session activity after widgets have laid out their text.
use crate::domain::RuntimeStatus;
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
    pub green: Option<Rgb>,
    pub background: Rgb,
}

const IDLE_YELLOW: Rgb = [255, 255, 170];
pub(crate) const IDLE_COLOR: Color = Color::Rgb(IDLE_YELLOW[0], IDLE_YELLOW[1], IDLE_YELLOW[2]);
const DELAY: Duration = Duration::from_millis(600);
const SWEEP: Duration = Duration::from_secs(1);
const PERIOD: Duration = Duration::from_millis(1100);
const PULSE_PERIOD: Duration = Duration::from_secs(3);
const FRAME: Duration = Duration::from_millis(32);

#[derive(Default)]
pub struct ActivityAnimation {
    palette: Cell<Option<Palette>>,
    shimmer_started: Cell<Option<Instant>>,
    pulse_started: Cell<Option<Instant>>,
    glyphs: RefCell<Vec<Glyph>>,
}

struct Glyph {
    position: Position,
    effect: Effect,
}

enum Effect {
    Shimmer { center: f64, width: f64 },
    Pulse,
}

impl ActivityAnimation {
    pub(crate) fn set_palette(&self, palette: Option<Palette>) -> bool {
        self.palette.replace(palette) != palette
    }

    pub(crate) fn enabled(&self) -> bool {
        self.palette.get().is_some()
    }

    pub(crate) fn supports(&self, status: RuntimeStatus) -> bool {
        match status {
            RuntimeStatus::Running => self.palette.get().is_some_and(|p| p.green.is_some()),
            RuntimeStatus::Idle => self.enabled(),
            _ => false,
        }
    }

    /// Within activity renderers, only green and pale-yellow spans carry animated status.
    /// Offset and width describe the source columns actually visible in this row.
    pub(crate) fn mark(&self, line: &Line<'_>, row: Rect, offset: usize) {
        let Some(palette) = self.palette.get().filter(|_| !row.is_empty()) else {
            return;
        };
        let end = offset.saturating_add(usize::from(row.width));
        let mut column = 0;
        let mut glyphs = self.glyphs.borrow_mut();
        for span in &line.spans {
            let start = column;
            let width = span.width();
            let foreground = line.style.patch(span.style).fg;
            let pulses = foreground == Some(IDLE_COLOR);
            let shimmers = foreground == Some(Color::Green)
                && palette.green.is_some()
                && !bidi_sensitive(&span.content);
            if start + width <= offset || !(pulses || shimmers) {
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
                        effect: if pulses {
                            Effect::Pulse
                        } else {
                            Effect::Shimmer {
                                center: (column - start) as f64 + glyph_width as f64 / 2.0,
                                width: width as f64,
                            }
                        },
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
        let Some(palette) = self.palette.get().filter(|_| !glyphs.is_empty()) else {
            glyphs.clear();
            self.shimmer_started.set(None);
            self.pulse_started.set(None);
            return None;
        };

        let shimmer_start = self.shimmer_started.get().unwrap_or(now);
        let pulse_start = self.pulse_started.get().unwrap_or(now);
        let shimmer_elapsed = now.saturating_duration_since(shimmer_start);
        let shimmer_phase = phase(shimmer_elapsed);
        let pulse_alpha = pulse_alpha(now.saturating_duration_since(pulse_start));
        let mut has_shimmer = false;
        let mut has_pulse = false;
        let buffer = frame.buffer_mut();
        for glyph in glyphs.drain(..) {
            let Some(cell) = buffer
                .cell_mut(glyph.position)
                .filter(|cell| cell.symbol() != " ")
            else {
                continue;
            };
            let background = match cell.bg {
                Color::Rgb(r, g, b) => [r, g, b],
                _ => palette.background,
            };
            match glyph.effect {
                Effect::Shimmer { center, width } if cell.fg == Color::Green => {
                    if let Some(green) = palette.green {
                        has_shimmer = true;
                        cell.fg = sweep_color(green, background, center, width, shimmer_phase);
                    }
                }
                Effect::Pulse if cell.fg == IDLE_COLOR => {
                    has_pulse = true;
                    cell.fg = blend(IDLE_YELLOW, background, pulse_alpha);
                }
                _ => {}
            }
        }

        self.shimmer_started
            .set(has_shimmer.then_some(shimmer_start));
        self.pulse_started.set(has_pulse.then_some(pulse_start));
        has_shimmer
            .then(|| now + shimmer_wait(shimmer_elapsed, shimmer_phase))
            .into_iter()
            .chain(has_pulse.then_some(now + FRAME))
            .min()
    }
}

fn shimmer_wait(elapsed: Duration, phase: Duration) -> Duration {
    if elapsed < DELAY {
        DELAY - elapsed
    } else if phase < SWEEP {
        FRAME.min(SWEEP - phase)
    } else {
        PERIOD - phase
    }
}

fn pulse_alpha(elapsed: Duration) -> f64 {
    let phase = elapsed.as_secs_f64() % PULSE_PERIOD.as_secs_f64();
    0.9 + 0.1 * (std::f64::consts::TAU * phase / PULSE_PERIOD.as_secs_f64()).cos()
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
    blend(green, background, 0.5 + 0.5 * intensity)
}

fn blend(foreground: Rgb, background: Rgb, alpha: f64) -> Color {
    let [r, g, b] = std::array::from_fn(|i| {
        (f64::from(foreground[i]) * alpha + f64::from(background[i]) * (1.0 - alpha)) as u8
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
    fn idle_pulse_shares_one_color_and_stops_when_hidden() {
        let animation = ActivityAnimation::default();
        let yellow = Style::default().fg(IDLE_COLOR);
        let idle = Line::styled("Idle", yellow);
        let other = Line::styled("tag", Style::default().fg(Color::Yellow));
        let mut terminal = Terminal::new(TestBackend::new(4, 2)).unwrap();
        let start = Instant::now();
        let mut draw = |ms, covered| {
            let now = start + Duration::from_millis(ms);
            let mut deadline = None;
            terminal
                .draw(|frame| {
                    let row = Rect::new(0, 0, 4, 1);
                    frame.render_widget(Paragraph::new(idle.clone()), row);
                    frame.render_widget(Paragraph::new(other.clone()), Rect::new(0, 1, 4, 1));
                    animation.mark(&idle, row, 0);
                    animation.mark(&other, Rect::new(0, 1, 4, 1), 0);
                    if covered {
                        animation.cover(row);
                    }
                    deadline = animation.finish(frame, now);
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(0, 1)].fg, Color::Yellow);
            let color = buffer[(0, 0)].fg;
            assert!((0..4).all(|x| buffer[(x, 0)].fg == color));
            (color, deadline.map(|deadline| deadline - now))
        };
        assert_eq!(draw(0, false), (IDLE_COLOR, None));
        animation.set_palette(Some(Palette {
            green: None,
            background: [0; 3],
        }));
        assert_eq!(draw(0, false), (IDLE_COLOR, Some(FRAME)));
        assert_eq!(draw(1500, false), (Color::Rgb(204, 204, 136), Some(FRAME)));
        assert_eq!(draw(3000, false), (IDLE_COLOR, Some(FRAME)));
        assert_eq!(draw(4500, true), (IDLE_COLOR, None));
        assert_eq!(draw(4501, false), (IDLE_COLOR, Some(FRAME)));
    }

    #[test]
    fn running_and_idle_effects_keep_independent_clocks_and_deadlines() {
        let animation = ActivityAnimation::default();
        animation.set_palette(Some(Palette {
            green: Some([0, 200, 0]),
            background: [0; 3],
        }));
        let mut terminal = Terminal::new(TestBackend::new(7, 2)).unwrap();
        let start = Instant::now();
        let mut draw = |ms, running, idle| {
            let now = start + Duration::from_millis(ms);
            let mut deadline = None;
            terminal
                .draw(|frame| {
                    for (visible, text, color, row) in [
                        (running, "Running", Color::Green, Rect::new(0, 0, 7, 1)),
                        (idle, "Idle", IDLE_COLOR, Rect::new(0, 1, 7, 1)),
                    ] {
                        if visible {
                            let line = Line::styled(text, Style::default().fg(color));
                            animation.mark(&line, row, 0);
                            frame.render_widget(Paragraph::new(line), row);
                        }
                    }
                    deadline = animation.finish(frame, now);
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            (
                deadline.map(|deadline| deadline - now),
                buffer[(3, 0)].fg,
                buffer[(0, 1)].fg,
            )
        };
        assert_eq!(draw(0, true, false).0, Some(DELAY));
        assert_eq!(
            draw(580, true, true),
            (
                Some(Duration::from_millis(20)),
                Color::Rgb(0, 100, 0),
                IDLE_COLOR
            )
        );
        assert_eq!(draw(1100, true, true).1, Color::Rgb(0, 200, 0));
        assert_eq!(draw(1600, true, true).0, Some(FRAME));
        assert_eq!(draw(1600, true, false).0, Some(Duration::from_millis(100)));
        assert_eq!(draw(1600, true, true).2, IDLE_COLOR);
        assert_eq!(draw(1601, false, false).0, None);
    }

    #[test]
    fn only_visible_complete_glyphs_keep_the_clock_running() {
        let animation = ActivityAnimation::default();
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
                    animation.mark(&label, row, offset);
                    animation.mark(&rtl, Rect::new(3, 0, 4, 1), 0);
                    if covered {
                        animation.cover(row);
                    }
                    deadline = animation.finish(frame, start + Duration::from_millis(elapsed));
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(3, 0)].fg, Color::Green);
            assert_eq!(buffer[(7, 0)].fg, Color::Green);
            (deadline, buffer[(0, 0)].clone(), buffer[(1, 0)].clone())
        };
        assert_eq!(draw(0, 0, false).1.fg, Color::Green);
        animation.set_palette(Some(Palette {
            green: Some([0, 200, 0]),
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
