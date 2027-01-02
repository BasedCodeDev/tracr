use super::*;
use crate::{checkout_preview::Review, domain::SessionKey};
use crossterm::event::{MouseButton, MouseEventKind};
use std::cell::Cell;
use unicode_width::UnicodeWidthStr;

impl View {
    pub(super) fn finished_prompt(&self, browser: &Browser) -> Option<(SessionKey, i64)> {
        if !self.terminal_focused()
            || self.checkout_preview.has_dialog()
            || self.review_captures_input()
        {
            return None;
        }
        let terminals = self.terminals.borrow();
        let id = terminals.active?;
        let session = terminals.open_terminals().find(|s| s.id == id)?;
        // Read-only terminals reserve Return for taking control.
        if !session.writable()
            || !terminals
                .conversation_display_status(session, browser)
                .finished
        {
            return None;
        }
        let key = terminals.context_key(session, browser)?;
        Some((key.clone(), browser.unseen_completions[key]))
    }
}

#[derive(Default)]
pub(super) struct Prompt {
    pub displayed: Option<(SessionKey, i64)>,
    review_owner: Option<(SessionKey, i64)>,
    review: Review,
    suppress: Option<KeyCode>,
    back: Cell<Rect>,
    run: Cell<Rect>,
}

impl Prompt {
    pub fn sync(&mut self, target: Option<(SessionKey, i64)>) {
        // Keep one hidden review across focus changes while it is still unread.
        if target.is_some() && self.review_owner != target {
            self.review_owner = target.clone();
            self.review = Review::default();
        }
        self.displayed = target;
    }

    pub async fn poll(&mut self, browser: &Browser) -> bool {
        // Completion refresh runs before the next draw. Don't start a new
        // lookup after handing the review to the preview controller.
        let Some((key, generation)) = &self.review_owner else {
            return false;
        };
        if browser.unseen_completions.get(key) != Some(generation) {
            self.review_owner = None;
            self.review = Review::default();
            return false;
        }
        if self.displayed.is_some() {
            self.review.poll(browser, Some(key)).await
        } else {
            false
        }
    }

    pub fn preview(
        &mut self,
        browser: &Browser,
        view: &mut View,
        edit: bool,
        turns: &mut crate::completion::Completions,
    ) -> rusqlite::Result<()> {
        let Some((key, generation)) = &self.displayed else {
            return Ok(());
        };
        let Some(owner) = view.checkout_preview_owner(browser) else {
            return Ok(());
        };
        if owner.key.as_ref() != Some(key) || view.finished_prompt(browser) != self.displayed {
            return Ok(());
        }
        if !preview_available(browser, view, &owner, edit) {
            return Ok(());
        }
        if turns.acknowledge(key, *generation)? {
            view.transferred_workspace.preview_covered = false;
            view.checkout_preview.press_checkout(
                browser,
                owner,
                Some(std::mem::take(&mut self.review)),
                edit,
            );
        }
        Ok(())
    }

    pub fn clicked_run(&self, event: &Event) -> bool {
        self.displayed.is_some() && clicked(event, self.run.get())
    }

    pub fn consume(
        &mut self,
        event: &Event,
        focused: bool,
        turns: &mut crate::completion::Completions,
    ) -> rusqlite::Result<bool> {
        if let Event::Key(key) = event
            && self.suppress == Some(key.code)
        {
            if key.kind != KeyEventKind::Repeat {
                self.suppress = None;
            }
            if key.kind != KeyEventKind::Press {
                return Ok(true);
            }
        }
        let Some((session, generation)) = &self.displayed else {
            return Ok(false);
        };
        if let Event::Key(key) = event
            && matches!(key.code, KeyCode::Enter | KeyCode::Esc)
        {
            if focused && key.kind == KeyEventKind::Press && key.modifiers.is_empty() {
                self.suppress = Some(key.code);
                turns.acknowledge(session, *generation)?;
            }
            return Ok(true);
        }
        if focused && clicked(event, self.back.get()) {
            turns.acknowledge(session, *generation)?;
            return Ok(true);
        }
        if matches!(event, Event::Mouse(_))
            || matches!(event, Event::Key(k) if k.modifiers.is_empty() && matches!(k.code, KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown))
        {
            self.review.input(event.clone());
            return Ok(true);
        }
        Ok(matches!(event, Event::Paste(_)))
    }

    pub fn draw(&self, frame: &mut Frame<'_>, browser: &Browser, view: &View) {
        self.back.set(Rect::default());
        self.run.set(Rect::default());
        let area = frame.area();
        if area.is_empty() {
            return;
        }

        if area.height < 6 || area.width < 24 {
            let rect = Rect::new(area.x, area.y + area.height / 2, area.width, 1);
            crate::modal::clear_popup(frame, rect);
            frame.render_widget(
                Paragraph::new(if area.width < 16 {
                    "Esc"
                } else {
                    "✓ Finished · Esc"
                })
                .centered(),
                rect,
            );
            return;
        }
        let terminals = view.terminals.borrow();
        let Some(session) = terminals
            .open_terminals()
            .find(|s| Some(s.id) == terminals.active)
        else {
            return;
        };
        let title = terminals.display_title(session, browser);
        let folder = terminals.context_folder(session, browser);
        let checkout = browser
            .repositories
            .values()
            .flat_map(|repo| repo.worktrees.iter().map(move |tree| (repo, tree)))
            .filter(|(_, tree)| folder.starts_with(&tree.path))
            .max_by_key(|(_, tree)| tree.path.components().count());
        let branch = checkout
            .and_then(|(_, tree)| tree.branch.as_deref())
            .and_then(|b| b.strip_prefix("refs/heads/"));
        let title = match checkout {
            Some((repo, _)) => format!("{} · {title}", crate::project::name(repo)),
            None => title,
        };
        let Some(footer) =
            self.review
                .draw_panel(frame, &title, branch, Some(indicator_color(view)), true)
        else {
            return;
        };
        let compact = footer.width < 40;
        let back = if compact {
            "[ Esc ]"
        } else {
            "[ Esc Back to chat ]"
        };
        let back_area = Rect {
            width: back.width() as u16,
            ..footer
        };
        self.back.set(back_area);
        frame.render_widget(
            Paragraph::new(back).style(Style::default().fg(Color::Cyan)),
            back_area,
        );
        let existing = view.checkout_preview.checkout_owner();
        let Some(owner) = view.checkout_preview_owner(browser) else {
            return;
        };
        if !preview_available(browser, view, &owner, false) {
            return;
        }
        let key = view.bindings.hint("preview.open", "F5");
        let switching = view.checkout_preview.different_checkout(browser, &owner);
        let action = if switching {
            "Switch preview"
        } else if existing.is_some() {
            "Show preview"
        } else {
            "Run"
        };
        let run = format!("[ {key} {action} ]");
        let available = footer.width.saturating_sub(back_area.width + 1);
        let run = if run.width() > available as usize {
            format!("[ {key} ]")
        } else {
            run
        };
        if run.width() > available as usize {
            return;
        }
        let width = run.width() as u16;
        let run_area = Rect {
            x: footer.right() - width,
            width,
            ..footer
        };
        self.run.set(run_area);
        frame.render_widget(
            Paragraph::new(run).style(
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            run_area,
        );
        if existing.is_none() || switching {
            let edit = format!(
                "{} Edit command",
                view.bindings.hint("preview.setup", "Shift+F5")
            );
            let gap = run_area.x - back_area.right();
            if edit.width() + 2 <= gap as usize {
                frame.render_widget(
                    Paragraph::new(edit).centered(),
                    Rect {
                        x: back_area.right(),
                        width: gap,
                        ..footer
                    },
                );
            }
        }
    }
}

fn clicked(event: &Event, area: Rect) -> bool {
    matches!(event, Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) && area.contains((m.column, m.row).into()))
}

fn preview_available(
    browser: &Browser,
    view: &View,
    owner: &crate::checkout_preview::Owner,
    edit: bool,
) -> bool {
    view.checkout_preview
        .can_preview_finished(browser, owner, edit)
        && !matches!(
            browser
                .ownership
                .get(&owner.folder)
                .and_then(|o| o.effective()),
            Some(crate::git_discovery::Outcome::NotRepository)
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_terminals_offer_escape_and_preserve_unknown_backgrounds() {
        let browser = super::super::cleanup_tests::entry_fixture(1, 1);
        for (width, height) in [(6, 1), (19, 2), (34, 5)] {
            let mut screen =
                Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            screen
                .draw(|frame| Prompt::default().draw(frame, &browser, &View::default()))
                .unwrap();
            let buffer = screen.backend().buffer();
            let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
            assert!(text.contains("Esc"));
            assert_eq!(buffer[(0, 0)].bg, Color::Reset);
        }
    }
}
