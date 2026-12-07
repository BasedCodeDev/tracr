//! Background of the session controlled by this view, after row layout.
use super::{Frame, Rect, light_background, mouse::Surface};
use ratatui::style::Color;
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

const SWEEP: Duration = Duration::from_millis(640);
const FRAME: Duration = Duration::from_millis(32);

pub struct Highlight {
    indexed_color: bool,
    pub(super) row: Cell<Option<Rect>>,
    mode: Cell<Option<Surface>>,
    sweep: Cell<Option<(u64, Instant)>>,
    pub(super) deadline: Cell<Option<Instant>>,
}

impl Default for Highlight {
    fn default() -> Self {
        Self {
            indexed_color: (crossterm::style::available_color_count() >= 256
                || std::env::var("TERM").is_ok_and(|term| term.ends_with("-direct")))
                && !crossterm::style::Colored::ansi_color_disabled_memoized(),
            row: Cell::default(),
            mode: Cell::default(),
            sweep: Cell::default(),
            deadline: Cell::default(),
        }
    }
}

impl Highlight {
    pub(super) fn list_item(
        &self,
        item: usize,
        lines: &crate::scrollbar::ListLines,
        top: usize,
        body: Rect,
    ) {
        let start = lines.top(item).max(top);
        let end = lines.top(item + 1).min(top + usize::from(body.height));
        if start < end && body.width > 0 {
            self.row.set(Some(Rect::new(
                body.x,
                body.y + (start - top) as u16,
                body.width,
                (end - start) as u16,
            )));
        }
    }

    pub(super) fn paint(
        &self,
        frame: &mut Frame<'_>,
        mode: Option<Surface>,
        terminal: Option<u64>,
        background: Option<[u8; 3]>,
        now: Instant,
    ) {
        let entering = self.mode.replace(mode) != mode;
        self.deadline.set(None);
        let Some((row, id)) = self
            .row
            .take()
            .zip(terminal)
            .filter(|_| background.is_some() || self.indexed_color)
        else {
            self.sweep.set(None);
            return;
        };
        if entering {
            self.sweep.set(Some((id, now)));
        }
        let elapsed = self.sweep.get().and_then(|(owner, start)| {
            let elapsed = now.saturating_duration_since(start);
            (owner == id && elapsed < SWEEP).then_some(elapsed)
        });
        if let Some(elapsed) = elapsed {
            self.deadline.set(Some(now + FRAME.min(SWEEP - elapsed)));
        } else {
            self.sweep.set(None);
        }
        let colors = background.map(|base| {
            let target = if light_background(base) {
                [90, 50, 140]
            } else {
                [190, 160, 255]
            };
            (base, target)
        });
        for x in 0..row.width {
            let strength = elapsed.map_or(0.0, |elapsed| {
                let center = elapsed.as_secs_f64() / SWEEP.as_secs_f64() * 1.4 - 0.2;
                let position = (f64::from(x) + 0.5) / f64::from(row.width);
                (1.0 - ((position - center) / 0.25).abs()).max(0.0)
            });
            let color = if let Some((base, target)) = colors {
                let mix = 0.12 + 0.12 * strength;
                let [r, g, b] = std::array::from_fn(|i| {
                    (f64::from(base[i]) * (1.0 - mix) + f64::from(target[i]) * mix).round() as u8
                });
                Color::Rgb(r, g, b)
            } else {
                Color::Indexed(235 + (strength * 3.0).round() as u8)
            };
            for y in row.y..row.bottom() {
                frame.buffer_mut()[(row.x + x, y)].bg = color;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn sweep_travels_once_and_never_restarts_on_reveal_or_reassignment() {
        let start = Instant::now();
        let cue = Highlight::default();
        let rect = Rect::new(1, 1, 20, 1);
        let mut display = Terminal::new(TestBackend::new(24, 3)).unwrap();
        let mut render = |ms, mode, visible: bool, owner| {
            cue.row.set(visible.then_some(rect));
            display
                .draw(|f| {
                    cue.paint(
                        f,
                        Some(mode),
                        Some(owner),
                        Some([16; 3]),
                        start + Duration::from_millis(ms),
                    )
                })
                .unwrap();
            let buffer = display.backend().buffer();
            assert_eq!(buffer[(0, 1)].bg, Color::Reset);
            (
                (buffer[(5, 1)].bg, buffer[(16, 1)].bg),
                cue.deadline.get().is_some(),
            )
        };
        assert!(render(0, Surface::Git, true, 1).1);
        let (left, running) = render(200, Surface::Git, true, 1);
        assert!(running);
        let (right, running) = render(440, Surface::Git, true, 1);
        assert!(running);
        let (steady, running) = render(640, Surface::Git, true, 1);
        assert!(!running);
        assert_eq!(steady.0, steady.1);
        assert_ne!(left.0, steady.0);
        assert_eq!(left.1, steady.1);
        assert_eq!(right.0, steady.0);
        assert_ne!(right.1, steady.1);
        assert_eq!(
            render(650, Surface::Sessions, false, 1),
            ((Color::Reset, Color::Reset), false)
        );
        assert_eq!(render(680, Surface::Sessions, true, 1), (steady, false));
        assert!(render(700, Surface::OpenSessions, true, 1).1);
        assert_eq!(render(740, Surface::OpenSessions, true, 2), (steady, false));
    }

    #[test]
    fn unanswered_background_probe_uses_available_color_and_keeps_marker() {
        let mut display = Terminal::new(TestBackend::new(12, 1)).unwrap();
        for indexed_color in [false, true] {
            let cue = Highlight {
                indexed_color,
                ..Default::default()
            };
            display
                .draw(|f| {
                    let area = f.area();
                    f.buffer_mut()[(0, 0)].set_symbol("▣");
                    cue.row.set(Some(area));
                    cue.paint(f, Some(Surface::Sessions), Some(1), None, Instant::now());
                })
                .unwrap();
            let marker = &display.backend().buffer()[(0, 0)];
            assert_eq!(marker.symbol(), "▣");
            assert_eq!(matches!(marker.bg, Color::Indexed(_)), indexed_color);
            assert_eq!(cue.deadline.get().is_some(), indexed_color);
        }
    }

    #[tokio::test]
    async fn only_the_controlled_session_row_is_tinted_in_each_mode() {
        use crate::{
            domain::RuntimeStatus,
            git_sessions::tests::{add_session, fixture},
            tui::{OpenSessionPicker, session_navigation::tests::paired_session},
        };
        let (mut browser, history) = fixture().await;
        let other = add_session(
            &mut browser,
            "Other session",
            "/repo",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Idle,
            1,
        );
        let local = add_session(
            &mut browser,
            "Local session",
            "/repo",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Idle,
            2,
        );
        let mut child = browser.saved_session(&local).unwrap();
        child.subagent = Some(crate::domain::Subagent {
            parent_id: Some(other.native_id.clone()),
            ..Default::default()
        });
        child.updated_at += 1;
        browser.apply(crate::browser::Update::Page {
            source: 0,
            generation: browser.generation,
            sessions: vec![child],
            warnings: vec![],
        });
        browser.open_folder("/repo".into());
        paired_session(|_, view, owner, command, _, _| {
            owner
                .launch(command, Some(other.clone()), "Other session".into())
                .unwrap();
            owner.publish_display(owner.active).unwrap();
            view.terminals.get_mut().wake_display_poll();
            view.terminals.get_mut().poll();
            view.terminals
                .get_mut()
                .launch(command, Some(local.clone()), "Local session".into())
                .unwrap();
            view.history = history;
            view.terminal_background = Some([16; 3]);
            crate::tui::seed_workspace(&browser, view);
            let mut display = Terminal::new(TestBackend::new(130, 32)).unwrap();
            for tab in 0..4 {
                if tab == 3 {
                    view.open_sessions = Some(OpenSessionPicker {
                        selected: Some(other.clone()),
                        ..Default::default()
                    });
                } else {
                    view.show_workspace_tab(tab);
                    view.search_selected = Some(other.clone());
                }
                display
                    .draw(|frame| crate::tui::draw(frame, &browser, view))
                    .unwrap();
                let buffer = display.backend().buffer();
                let rows: Vec<_> = buffer.content.chunks(130).collect();
                let row = rows
                    .iter()
                    .position(|row| {
                        row.iter().any(|c| {
                            c.symbol() == "▣" && c.fg == crate::activity_animation::LAVENDER
                        })
                    })
                    .unwrap_or_else(|| {
                        panic!(
                            "no local row on tab {tab}: {}",
                            rows.iter()
                                .map(|r| r.iter().map(|c| c.symbol()).collect::<String>())
                                .collect::<Vec<_>>()
                                .join("\n")
                        )
                    });
                let marker = rows[row]
                    .iter()
                    .find(|c| c.symbol() == "▣" && c.fg == crate::activity_animation::LAVENDER)
                    .unwrap();
                assert!(
                    buffer
                        .content
                        .iter()
                        .any(|c| c.symbol() == "↪" && c.fg == crate::activity_animation::LAVENDER),
                    "missing remote parent on tab {tab}"
                );
                assert_ne!(marker.bg, Color::Reset, "tab {tab}");
                assert!(rows[row].iter().filter(|c| c.bg != Color::Reset).count() > 10);
                assert!(
                    rows.iter()
                        .enumerate()
                        .filter(|(i, _)| *i != row)
                        .all(|(_, r)| !r.iter().any(|c| c.bg == marker.bg)),
                    "tab {tab}"
                );
                assert!(view.open_highlight.deadline.get().is_some(), "tab {tab}");
            }
            view.open_sessions.as_mut().unwrap().selected = Some(local.clone());
            display
                .draw(|frame| crate::tui::draw(frame, &browser, view))
                .unwrap();
            let marker = display
                .backend()
                .buffer()
                .content
                .iter()
                .find(|c| c.symbol() == "▣" && c.fg == crate::activity_animation::LAVENDER)
                .unwrap();
            assert_eq!(
                Some(marker.bg),
                crate::tui::selection_style(true, view.terminal_background).bg
            );
            assert!(view.open_highlight.deadline.get().is_none());
            view.open_sessions.as_mut().unwrap().selected = Some(other.clone());
            display
                .draw(|frame| crate::tui::draw(frame, &browser, view))
                .unwrap();
            assert!(view.open_highlight.deadline.get().is_none());
            view.open_sessions = None;
            view.show_workspace_tab(1);
            view.search_selected = Some(other);
            view.search_query = "Other session".into();
            display
                .draw(|frame| crate::tui::draw(frame, &browser, view))
                .unwrap();
            assert!(
                !display
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .any(|c| c.symbol() == "▣")
            );
            view.search_query.clear();
            display
                .draw(|frame| crate::tui::draw(frame, &browser, view))
                .unwrap();
            assert!(
                display
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .any(|c| c.symbol() == "▣" && c.bg != Color::Reset)
            );
            assert!(view.open_highlight.deadline.get().is_none());

            // The result index survives a focus change between the field and the list.
            view.show_workspace_tab(0);
            display
                .draw(|frame| crate::tui::draw(frame, &browser, view))
                .unwrap();
            view.show_workspace_tab(1);
            view.search_selected = Some(local);
            let selected_bg = crate::tui::selection_style(true, view.terminal_background)
                .bg
                .unwrap();
            for (control, sweeping) in [(0, true), (4, false), (0, false)] {
                view.search_control = control;
                display
                    .draw(|frame| crate::tui::draw(frame, &browser, view))
                    .unwrap();
                let buffer = display.backend().buffer();
                let mut rows = buffer.content.chunks(usize::from(buffer.area.width));
                let row = rows
                    .clone()
                    .find(|row| row.iter().any(|c| c.symbol() == "▣"))
                    .unwrap();
                assert_eq!(row.iter().any(|c| c.symbol() == ">"), control == 4);
                assert_eq!(
                    rows.any(|row| {
                        let text = row.iter().map(|c| c.symbol()).collect::<String>();
                        text.contains("Search: ▏")
                    }),
                    control == 0
                );
                let marker = row.iter().find(|c| c.symbol() == "▣").unwrap();
                assert_ne!(marker.bg, Color::Reset);
                assert_eq!(marker.bg == selected_bg, control == 4);
                assert_eq!(view.open_highlight.deadline.get().is_some(), sweeping);
            }
        });
    }
}
