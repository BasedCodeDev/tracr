//! Animate visible session activity after widgets have laid out their text.
use crate::domain::{DisplayStatus, RuntimeStatus};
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

pub(crate) const FRAMES: [&str; 10] = ["⠋ ", "⠙ ", "⠹ ", "⠸ ", "⠼ ", "⠴ ", "⠦ ", "⠧ ", "⠇ ", "⠏ "];
pub(crate) const INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Indicator {
    Working,
    Static(&'static str),
}

impl From<DisplayStatus> for Indicator {
    fn from(status: DisplayStatus) -> Self {
        match status.runtime {
            _ if status.reviewing => Self::Static("▶ "),
            RuntimeStatus::Running => Self::Working,
            RuntimeStatus::Waiting { .. } => Self::Static("? "),
            RuntimeStatus::Error => Self::Static("! "),
            RuntimeStatus::Idle if status.finished => Self::Static("✓ "),
            _ => Self::Static(""),
        }
    }
}

pub(crate) type Rgb = [u8; 3];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Palette {
    pub green: Option<Rgb>,
}

pub(crate) const REVIEWING: Color = Color::Rgb(145, 245, 180);
pub(crate) const RUNNING: Color = Color::Rgb(86, 206, 128);
pub(crate) const LAVENDER: Color = Color::Rgb(190, 160, 255);
pub(crate) const VIOLET: Color = Color::Rgb(112, 70, 173);
const INDICATOR_PERIOD: Duration = Duration::from_millis(1040);
const INDICATOR_FRAME: Duration = Duration::from_millis(80);
const IDLE_YELLOW: Rgb = [255, 255, 170];
pub(crate) const IDLE_COLOR: Color = Color::Rgb(IDLE_YELLOW[0], IDLE_YELLOW[1], IDLE_YELLOW[2]);
const WAITING_ORANGE: Rgb = [255, 165, 0];
pub(crate) const WAITING_COLOR: Color =
    Color::Rgb(WAITING_ORANGE[0], WAITING_ORANGE[1], WAITING_ORANGE[2]);
const DELAY: Duration = Duration::from_millis(600);
const SWEEP: Duration = Duration::from_secs(1);
const PERIOD: Duration = Duration::from_millis(1100);
const PULSE_PERIOD: Duration = Duration::from_millis(600);
const PULSE_ROW_DELAY: Duration = Duration::from_millis(35);
const ATTENTION_PULSE_PERIOD: Duration = Duration::from_millis(400);
const FRAME: Duration = Duration::from_millis(32);

#[derive(Default)]
pub struct ActivityAnimation {
    palette: Cell<Option<Palette>>,
    spinner_started: Cell<Option<Instant>>,
    spinner_frame: Cell<usize>,
    spinner_drawn: Cell<bool>,
    shimmer_started: Cell<Option<Instant>>,
    pulse_started: Cell<Option<Instant>>,
    waiting_started: Cell<Option<Instant>>,
    finished_started: Cell<Option<Instant>>,
    finished_frame_color: Cell<Option<Color>>,
    finished_drawn: Cell<bool>,
    indicator_drawn: Cell<bool>,
    indicator_started: Cell<Option<Instant>>,
    glyphs: RefCell<Vec<Glyph>>,
}

struct Glyph {
    position: Position,
    effect: Effect,
}

enum Effect {
    Shimmer { center: f64, width: f64 },
    Pulse { content_row: usize },
    Waiting,
}

impl ActivityAnimation {
    pub(crate) fn status_label(&self, status: DisplayStatus, label: &str) -> String {
        if status.reviewing {
            self.note_indicator();
        }
        let prefix = match Indicator::from(status) {
            Indicator::Working => {
                self.spinner_drawn.set(true);
                FRAMES[self.spinner_frame.get()]
            }
            Indicator::Static("") if status.runtime == RuntimeStatus::Idle => "○ ",
            Indicator::Static("") => "  ",
            Indicator::Static(prefix) => prefix,
        };
        format!("{prefix}{label}")
    }

    fn spinner_deadline(&self, frame: &mut Frame<'_>, now: Instant) -> Option<Instant> {
        // Lists also build rows outside the viewport. Only animate a visible spinner.
        let symbol = FRAMES[self.spinner_frame.get()].trim_end();
        if !self.spinner_drawn.replace(false)
            || !frame
                .buffer_mut()
                .content
                .iter()
                .any(|cell| cell.fg == RUNNING && cell.symbol() == symbol)
        {
            self.spinner_started.set(None);
            return None;
        }
        let start = self.spinner_started.get().unwrap_or(now);
        self.spinner_started.set(Some(start));
        Some(
            now + INTERVAL
                - Duration::from_millis(
                    (now.saturating_duration_since(start).as_millis() % INTERVAL.as_millis())
                        as u64,
                ),
        )
    }

    pub(crate) fn set_palette(&self, palette: Option<Palette>) -> bool {
        self.palette.replace(palette) != palette
    }

    pub(crate) fn enabled(&self) -> bool {
        self.palette.get().is_some()
    }

    pub(crate) fn supports(&self, status: RuntimeStatus) -> bool {
        match status {
            RuntimeStatus::Running => self.palette.get().is_some_and(|p| p.green.is_some()),
            RuntimeStatus::Idle | RuntimeStatus::Waiting { .. } => self.enabled(),
            _ => false,
        }
    }

    /// Register the status-colored spans of a visible activity cue.
    /// Offset and width describe the visible source columns. The unscrolled
    /// content row keeps the pulse phase attached to the cue as it moves.
    pub(crate) fn mark(&self, line: &Line<'_>, row: Rect, offset: usize, content_row: usize) {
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
            let waiting = foreground == Some(WAITING_COLOR);
            let pulses = foreground == Some(IDLE_COLOR);
            let shimmers = foreground == Some(RUNNING)
                && palette.green.is_some()
                && !span.content.starts_with(FRAMES[self.spinner_frame.get()])
                && !bidi_sensitive(&span.content);
            if start + width <= offset || !(waiting || pulses || shimmers) {
                column += width;
                continue;
            }
            for grapheme in span.content.graphemes(true) {
                let glyph_width = grapheme.width();
                let next = column + glyph_width;
                if column >= end {
                    return;
                }
                if column >= offset && next <= end && glyph_width > 0 && !grapheme.trim().is_empty()
                {
                    glyphs.push(Glyph {
                        position: Position::new(row.x + (column - offset) as u16, row.y),
                        effect: if waiting {
                            Effect::Waiting
                        } else if pulses {
                            Effect::Pulse { content_row }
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

    pub(crate) fn begin_frame(&self, now: Instant, base: Color) {
        let ticks = self.spinner_started.get().map_or(0, |start| {
            now.saturating_duration_since(start).as_millis() / INTERVAL.as_millis()
        });
        self.spinner_frame
            .set((ticks % FRAMES.len() as u128) as usize);
        self.spinner_drawn.set(false);
        let elapsed = self
            .finished_started
            .get()
            .map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        let color = if self.enabled() {
            indicator_tint(base, attention_intensity(elapsed))
        } else {
            base
        };
        self.finished_frame_color.set(Some(color));
        self.finished_drawn.set(false);
    }

    pub(crate) fn finished_color(&self) -> Color {
        self.finished_drawn.set(true);
        self.finished_frame_color.get().unwrap_or(LAVENDER)
    }

    fn finished_deadline(&self, now: Instant) -> Option<Instant> {
        let drawn = self.finished_drawn.replace(false) && self.enabled();
        self.finished_started
            .set(drawn.then(|| self.finished_started.get().unwrap_or(now)));
        drawn.then_some(now + FRAME)
    }

    pub(crate) fn note_indicator(&self) {
        self.indicator_drawn.set(true);
    }

    fn pulse_indicators(&self, frame: &mut Frame<'_>, now: Instant) -> Option<Instant> {
        let start = self.indicator_started.get().unwrap_or(now);
        let mut visible = false;
        if self.indicator_drawn.replace(false) && self.enabled() {
            let phase =
                now.saturating_duration_since(start).as_secs_f64() / INDICATOR_PERIOD.as_secs_f64();
            let intensity = (1.0 - (std::f64::consts::TAU * phase).cos()) * 0.5;
            // Inspect the composed frame so clipped rows and covered indicators cannot
            // keep the redraw timer awake. Only change the indicator foreground.
            for cell in &mut frame.buffer_mut().content {
                if cell.symbol() == "▶" && cell.fg == REVIEWING {
                    cell.fg = Color::Rgb(
                        interpolate_channel(145, 200, intensity),
                        interpolate_channel(245, 255, intensity),
                        interpolate_channel(180, 220, intensity),
                    );
                    visible = true;
                } else if matches!(cell.symbol(), "↪" | "⑂") && matches!(cell.fg, LAVENDER | VIOLET)
                {
                    cell.fg = indicator_tint(cell.fg, intensity);
                    visible = true;
                }
            }
        }
        self.indicator_started.set(visible.then_some(start));
        visible.then_some(now + INDICATOR_FRAME)
    }

    pub(crate) fn finish(&self, frame: &mut Frame<'_>, now: Instant) -> Option<Instant> {
        let label_or_indicator_deadline = self
            .pulse_indicators(frame, now)
            .into_iter()
            .chain(self.finished_deadline(now))
            .chain(self.spinner_deadline(frame, now))
            .min();
        let mut glyphs = self.glyphs.borrow_mut();
        let Some(palette) = self.palette.get().filter(|_| !glyphs.is_empty()) else {
            glyphs.clear();
            self.shimmer_started.set(None);
            self.pulse_started.set(None);
            self.waiting_started.set(None);
            return label_or_indicator_deadline;
        };

        let shimmer_start = self.shimmer_started.get().unwrap_or(now);
        let pulse_start = self.pulse_started.get().unwrap_or(now);
        let waiting_start = self.waiting_started.get().unwrap_or(now);
        let shimmer_elapsed = now.saturating_duration_since(shimmer_start);
        let shimmer_phase = phase(shimmer_elapsed);
        let pulse_elapsed = now.saturating_duration_since(pulse_start);
        let waiting_elapsed = now.saturating_duration_since(waiting_start);
        let waiting_color = waiting_pulse_color(waiting_elapsed);
        let mut pulse_row_color = None;
        let mut has_shimmer = false;
        let mut has_pulse = false;
        let mut has_waiting_pulse = false;
        let buffer = frame.buffer_mut();
        for glyph in glyphs.drain(..) {
            let Some(cell) = buffer
                .cell_mut(glyph.position)
                .filter(|cell| cell.symbol() != " ")
            else {
                continue;
            };
            match glyph.effect {
                Effect::Shimmer { center, width } if cell.fg == RUNNING => {
                    if let Some(green) = palette.green {
                        has_shimmer = true;
                        cell.fg = sweep_color(green, center, width, shimmer_phase);
                    }
                }
                Effect::Pulse { content_row } if cell.fg == IDLE_COLOR => {
                    has_pulse = true;
                    cell.fg = match pulse_row_color {
                        Some((row, color)) if row == content_row => color,
                        _ => {
                            let color = pulse_color(pulse_elapsed, content_row);
                            pulse_row_color = Some((content_row, color));
                            color
                        }
                    };
                }
                Effect::Waiting if cell.fg == WAITING_COLOR => {
                    has_waiting_pulse = true;
                    cell.fg = waiting_color;
                }
                _ => {}
            }
        }

        self.shimmer_started
            .set(has_shimmer.then_some(shimmer_start));
        self.pulse_started.set(has_pulse.then_some(pulse_start));
        self.waiting_started
            .set(has_waiting_pulse.then_some(waiting_start));
        has_shimmer
            .then(|| now + shimmer_wait(shimmer_elapsed, shimmer_phase))
            .into_iter()
            .chain((has_pulse || has_waiting_pulse).then_some(now + FRAME))
            .chain(label_or_indicator_deadline)
            .min()
    }
}

fn indicator_tint(base: Color, intensity: f64) -> Color {
    let Color::Rgb(r, g, b) = base else {
        return base;
    };
    let target = if base == LAVENDER { 255 } else { 0 };
    let tint = |channel| interpolate_channel(channel, target, 0.32 * intensity);
    Color::Rgb(tint(r), tint(g), tint(b))
}

fn attention_intensity(elapsed: Duration) -> f64 {
    let phase = elapsed.as_secs_f64() % ATTENTION_PULSE_PERIOD.as_secs_f64();
    (1.0 - (std::f64::consts::TAU * phase / ATTENTION_PULSE_PERIOD.as_secs_f64()).cos()) / 2.0
}

fn waiting_pulse_color(elapsed: Duration) -> Color {
    let intensity = attention_intensity(elapsed);
    let [r, g, b] = WAITING_ORANGE;
    Color::Rgb(
        r,
        interpolate_channel(g, 210, intensity),
        interpolate_channel(b, 128, intensity),
    )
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

fn pulse_color(elapsed: Duration, content_row: usize) -> Color {
    let period = PULSE_PERIOD.as_nanos();
    let delay = (content_row as u128 * PULSE_ROW_DELAY.as_nanos()) % period;
    let phase = ((elapsed.as_nanos() + period - delay) % period) as f64 / period as f64;
    let intensity = (1.0 - (std::f64::consts::TAU * phase).cos()) / 2.0;
    let [r, g, b] = IDLE_YELLOW;
    Color::Rgb(r, g, interpolate_channel(b, 194, intensity))
}

fn phase(elapsed: Duration) -> Duration {
    let nanos = elapsed.saturating_sub(DELAY).as_nanos() % PERIOD.as_nanos();
    Duration::from_nanos(nanos as u64)
}

fn sweep_color(green: Rgb, center: f64, width: f64, phase: Duration) -> Color {
    let half_width = (width * 0.1).max(3.0);
    let progress = phase.min(SWEEP).as_secs_f64() / SWEEP.as_secs_f64();
    let position = progress * (width + 2.0 * half_width) - half_width;
    let distance = ((center - position).abs() / half_width).min(1.0);
    let intensity = (1.0 + (std::f64::consts::PI * distance).cos()) / 2.0;
    let [r, g, b] = green.map(|channel| interpolate_channel(channel, u8::MAX, 0.25 * intensity));
    Color::Rgb(r, g, b)
}

fn interpolate_channel(base: u8, peak: u8, amount: f64) -> u8 {
    let base = f64::from(base);
    (base + (f64::from(peak) - base) * amount).round() as u8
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
    fn visible_spinners_share_frames_without_palette_or_hidden_redraws() {
        let animation = ActivityAnimation::default();
        let mut terminal = Terminal::new(TestBackend::new(9, 2)).unwrap();
        let start = Instant::now();
        let status = DisplayStatus {
            runtime: RuntimeStatus::Running,
            finished: false,
            reviewing: false,
        };
        for (ms, expected, next) in [
            (0, "⠋", 100),
            (99, "⠋", 100),
            (100, "⠙", 200),
            (1000, "⠋", 1100),
            (1010, "", 0),
        ] {
            let now = start + Duration::from_millis(ms);
            terminal
                .draw(|frame| {
                    animation.begin_frame(now, LAVENDER);
                    for y in 0..2 {
                        let label = animation.status_label(status, "Running");
                        if !expected.is_empty() {
                            frame.render_widget(
                                Paragraph::new(Line::styled(label, Style::default().fg(RUNNING))),
                                Rect::new(0, y, 9, 1),
                            );
                            assert_eq!(frame.buffer_mut()[(0, y)].symbol(), expected);
                        }
                    }
                    assert_eq!(
                        animation.finish(frame, now),
                        (next != 0).then_some(start + Duration::from_millis(next))
                    );
                })
                .unwrap();
        }
    }

    #[test]
    fn indicator_pulse_preserves_the_glyph_and_stops_when_hidden() {
        let start = Instant::now();
        for (base, peak) in [
            (REVIEWING, Color::Rgb(200, 255, 220)),
            (LAVENDER, Color::Rgb(211, 190, 255)),
            (VIOLET, Color::Rgb(76, 48, 118)),
        ] {
            let animation = ActivityAnimation::default();
            animation.set_palette(Some(Palette { green: None }));
            let mut terminal = Terminal::new(TestBackend::new(2, 1)).unwrap();
            for (ms, symbol, expected, scheduled) in [
                (0, "↪", base, true),
                (520, "⑂", peak, true),
                (1040, "↪", base, true),
                (1560, "▣", base, false),
                (2500, "x", base, false),
            ] {
                terminal
                    .draw(|frame| {
                        let symbol = if base == REVIEWING && scheduled {
                            "▶"
                        } else {
                            symbol
                        };
                        animation.note_indicator();
                        let row = frame.area();
                        frame.render_widget(
                            Paragraph::new(Line::styled(symbol, Style::default().fg(base))),
                            row,
                        );
                        assert_eq!(
                            animation
                                .finish(frame, start + Duration::from_millis(ms))
                                .is_some(),
                            scheduled
                        );
                        assert_eq!(frame.buffer_mut()[(0, 0)].fg, expected);
                        assert_eq!(frame.buffer_mut()[(0, 0)].symbol(), symbol);
                    })
                    .unwrap();
            }
        }
    }

    #[test]
    fn sweep_has_a_soft_peak_and_repeats_after_the_pause() {
        let green = [20, 200, 40];
        let color = |center, elapsed| sweep_color(green, center, 7.0, phase(elapsed));
        let at = Duration::from_millis;
        for elapsed in [0, 599, 1600, 1699] {
            assert_eq!(color(0.5, at(elapsed)), Color::Rgb(20, 200, 40));
        }
        assert_eq!(color(3.5, at(1100)), Color::Rgb(79, 214, 94));
        assert_eq!(color(5.0, at(1100)), Color::Rgb(49, 207, 67));
        assert_ne!(color(0.5, at(850)), color(6.5, at(850)));
        assert_eq!(color(0.5, at(850)), color(6.5, at(1350)));
        assert_eq!(color(0.5, at(850)), color(0.5, at(1950)));
    }

    #[test]
    fn waiting_pulse_changes_only_the_text_color() {
        use ratatui::style::Modifier;

        let animation = ActivityAnimation::default();
        let label = Line::styled(
            "Needs input",
            Style::default()
                .fg(WAITING_COLOR)
                .add_modifier(Modifier::BOLD),
        );
        let mut terminal = Terminal::new(TestBackend::new(12, 1)).unwrap();
        let start = Instant::now();
        let mut draw = |ms, covered| {
            let now = start + Duration::from_millis(ms);
            let mut deadline = None;
            terminal
                .draw(|frame| {
                    let row = frame.area();
                    frame.render_widget(Paragraph::new(label.clone()), row);
                    animation.mark(&label, row, 0, 0);
                    if covered {
                        animation.cover(row);
                    }
                    deadline = animation.finish(frame, now);
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let color = buffer[(0, 0)].fg;
            for (i, ch) in "Needs input".chars().enumerate() {
                let cell = &buffer[(i as u16, 0)];
                assert_eq!(cell.symbol(), ch.to_string());
                if ch != ' ' {
                    assert_eq!(cell.fg, color);
                }
                assert_eq!(cell.modifier, Modifier::BOLD);
            }
            assert_eq!(buffer[(11, 0)].symbol(), " ");
            (color, deadline.map(|d| d - now))
        };
        assert_eq!(draw(0, false), (WAITING_COLOR, None));
        animation.set_palette(Some(Palette { green: None }));
        assert_eq!(draw(0, false), (WAITING_COLOR, Some(FRAME)));
        assert_eq!(draw(100, false), (Color::Rgb(255, 188, 64), Some(FRAME)));
        assert_eq!(draw(200, false), (Color::Rgb(255, 210, 128), Some(FRAME)));
        assert_eq!(draw(300, false), (Color::Rgb(255, 188, 64), Some(FRAME)));
        assert_eq!(draw(400, false), (WAITING_COLOR, Some(FRAME)));
        assert_eq!(draw(600, false), (Color::Rgb(255, 210, 128), Some(FRAME)));
        assert_eq!(draw(650, true), (WAITING_COLOR, None));
        assert_eq!(draw(660, false), (WAITING_COLOR, Some(FRAME)));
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
                    animation.mark(&idle, row, 0, 0);
                    animation.mark(&other, Rect::new(0, 1, 4, 1), 0, 1);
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
        animation.set_palette(Some(Palette { green: None }));
        assert_eq!(draw(0, false), (IDLE_COLOR, Some(FRAME)));
        assert_eq!(draw(150, false), (Color::Rgb(255, 255, 182), Some(FRAME)));
        assert_eq!(draw(300, false), (Color::Rgb(255, 255, 194), Some(FRAME)));
        assert_eq!(draw(450, false), (Color::Rgb(255, 255, 182), Some(FRAME)));
        assert_eq!(draw(600, false), (IDLE_COLOR, Some(FRAME)));
        assert_eq!(draw(4500, true), (IDLE_COLOR, None));
        assert_eq!(draw(4501, false), (IDLE_COLOR, Some(FRAME)));
    }

    #[test]
    fn idle_rows_peak_at_different_times_and_retain_phase_on_scroll() {
        let animation = ActivityAnimation::default();
        animation.set_palette(Some(Palette { green: None }));
        let idle = Line::styled("Idle", Style::default().fg(IDLE_COLOR));
        let mut terminal = Terminal::new(TestBackend::new(4, 2)).unwrap();
        let start = Instant::now();
        let mut draw = |elapsed, top| {
            terminal
                .draw(|frame| {
                    for y in 0..2 {
                        let row = Rect::new(0, y, 4, 1);
                        animation.mark(&idle, row, 0, top + usize::from(y));
                        frame.render_widget(Paragraph::new(idle.clone()), row);
                    }
                    assert!(
                        animation
                            .finish(frame, start + Duration::from_millis(elapsed))
                            .is_some()
                    );
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            [0, 1].map(|y| {
                let color = buffer[(0, y)].fg;
                assert!((0..4).all(|x| buffer[(x, y)].fg == color));
                color
            })
        };
        let peak = Color::Rgb(255, 255, 194);
        draw(0, 0);
        let [first, second] = draw(300, 0);
        assert_eq!(first, peak);
        assert_ne!(second, peak);
        assert_eq!(draw(300, 1)[0], second);
        let [first, second] = draw(335, 0);
        assert_ne!(first, peak);
        assert_eq!(second, peak);
        assert_eq!(draw(935, 0)[1], peak);
    }

    #[test]
    fn running_and_idle_effects_keep_independent_clocks_and_deadlines() {
        let animation = ActivityAnimation::default();
        animation.set_palette(Some(Palette {
            green: Some([0, 200, 0]),
        }));
        let mut terminal = Terminal::new(TestBackend::new(7, 2)).unwrap();
        let start = Instant::now();
        let mut draw = |ms, running, idle| {
            let now = start + Duration::from_millis(ms);
            let mut deadline = None;
            terminal
                .draw(|frame| {
                    for (visible, text, color, row) in [
                        (running, "Running", RUNNING, Rect::new(0, 0, 7, 1)),
                        (idle, "Idle", IDLE_COLOR, Rect::new(0, 1, 7, 1)),
                    ] {
                        if visible {
                            let line = Line::styled(text, Style::default().fg(color));
                            animation.mark(&line, row, 0, 0);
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
                Color::Rgb(0, 200, 0),
                IDLE_COLOR
            )
        );
        assert_eq!(draw(1100, true, true).1, Color::Rgb(64, 214, 64));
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
        let green = Style::default().fg(RUNNING);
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
                    animation.mark(&label, row, offset, 0);
                    animation.mark(&rtl, Rect::new(3, 0, 4, 1), 0, 0);
                    if covered {
                        animation.cover(row);
                    }
                    deadline = animation.finish(frame, start + Duration::from_millis(elapsed));
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(3, 0)].fg, RUNNING);
            assert_eq!(buffer[(7, 0)].fg, RUNNING);
            (deadline, buffer[(0, 0)].clone(), buffer[(1, 0)].clone())
        };
        assert_eq!(draw(0, 0, false).1.fg, RUNNING);
        animation.set_palette(Some(Palette {
            green: Some([0, 200, 0]),
        }));
        let (deadline, first, wide) = draw(0, 0, false);
        assert_eq!(deadline, Some(start + DELAY));
        assert_eq!(first.symbol(), "e\u{0301}");
        assert_eq!(wide.symbol(), "界");
        assert_eq!(first.fg, Color::Rgb(0, 200, 0));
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
