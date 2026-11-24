//! Mouse routing uses only geometry and identities from the last completed draw.
use super::{Browser, Command, View, attention, execute_command, preview_runtime};
use crate::domain::SessionKey;
use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind as Kind};
use ratatui::layout::Rect;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Session(SessionKey),
    TerminalRow(u64),
    Terminal(u64),
    Preview(SessionKey),
    Attention(attention::Control),
    Actions,
    Bindings,
    Setup,
    Review,
    Barrier,
}

#[derive(Default)]
pub(super) struct HitMap(Vec<(Rect, Target)>);

impl HitMap {
    pub(super) fn add(&mut self, rect: Rect, target: Target) {
        if !rect.is_empty() {
            self.0.push((rect, target));
        }
    }

    pub(super) fn block(&mut self, area: Rect, target: Target) {
        self.0.clear();
        self.add(area, target);
    }

    pub(super) fn terminal(&mut self, view: &View) {
        let terminals = view.terminals.borrow();
        if terminals.visible
            && let Some(id) = terminals.active
        {
            self.add(terminals.area, Target::Terminal(id));
        }
    }

    fn hit(&self, event: MouseEvent) -> Option<&Target> {
        self.0
            .iter()
            .rev()
            .find(|(area, _)| area.contains((event.column, event.row).into()))
            .map(|(_, target)| target)
    }
}

#[derive(Default)]
pub(super) struct Router {
    hits: HitMap,
    // Capture only a press that started a local selection or a child mouse gesture.
    pressed: Option<(u64, MouseButton, Rect)>,
}

impl Router {
    pub(super) fn invalidate(&mut self, view: &mut View) {
        self.publish(HitMap::default(), view);
    }

    pub(super) fn publish(&mut self, hits: HitMap, view: &mut View) {
        if let Some((id, _, rect)) = self.pressed
            && !hits.0.contains(&(rect, Target::Terminal(id)))
        {
            self.pressed = None;
            view.terminals.get_mut().cancel_mouse(id);
        }
        self.hits = hits;
    }

    fn target(&self, event: MouseEvent) -> Option<Target> {
        match event.kind {
            Kind::Up(button) | Kind::Drag(button) => self
                .pressed
                .filter(|(_, pressed, _)| *pressed == button)
                .map(|(id, _, _)| Target::Terminal(id)),
            _ => self.hits.hit(event).cloned(),
        }
    }

    /// Returns whether input may have changed the UI and needs a redraw.
    pub(super) fn dispatch(
        &mut self,
        event: MouseEvent,
        browser: &mut Browser,
        view: &mut View,
    ) -> bool {
        if matches!(event.kind, Kind::Down(_))
            && let Some((id, _, _)) = self.pressed.take()
        {
            view.terminals.get_mut().cancel_mouse(id);
        }
        let target = self.target(event);
        if matches!(event.kind, Kind::Up(_)) && target.is_some() {
            self.pressed = None;
        }
        match target {
            Some(Target::Actions) if event.kind == Kind::Down(MouseButton::Left) => {
                super::open_help(browser, view);
                true
            }
            Some(Target::Bindings) if event.kind != Kind::Moved => {
                if let Some(editor) = &mut view.binding_editor
                    && editor.input(&mut view.bindings, Event::Mouse(event))
                {
                    view.binding_editor = None;
                }
                true
            }
            Some(Target::Attention(control)) if event.kind == Kind::Down(MouseButton::Left) => {
                attention::click(control, browser, view);
                true
            }
            Some(Target::Setup) if event.kind != Kind::Moved => {
                view.checkout_preview
                    .input(Event::Mouse(event), |owner| preview_runtime(browser, owner));
                true
            }
            Some(Target::Review) if event.kind != Kind::Moved => {
                view.checkout_preview.review_input(Event::Mouse(event));
                true
            }
            Some(Target::Preview(key))
                if event.kind == Kind::Down(MouseButton::Left)
                    && super::preview_session(browser, view)
                        .is_some_and(|session| session.key == key) =>
            {
                let _ = execute_command(Command::GitSelectWorktree, browser, view);
                true
            }
            Some(Target::Terminal(id)) if view.terminals.get_mut().active == Some(id) => {
                let terminals = view.terminals.get_mut();
                let result = terminals.mouse(event);
                if let Err(error) = result {
                    view.message = Some(error.to_string());
                    return true;
                }
                if let Kind::Down(button) = event.kind
                    && terminals.mouse_pressed(id)
                {
                    self.pressed = Some((id, button, terminals.area));
                }
                event.kind != Kind::Moved
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{
        cleanup_tests::{entry_fixture, launch_folder_terminal},
        draw_frame,
    };
    use ratatui::{Terminal, backend::TestBackend};
    use std::path::Path;

    fn event(kind: Kind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }
    }

    fn render(display: &mut Terminal<TestBackend>, browser: &Browser, view: &View) -> HitMap {
        let mut hits = HitMap::default();
        display
            .draw(|frame| draw_frame(frame, browser, view, &mut hits))
            .unwrap();
        hits
    }

    #[test]
    fn scrolled_rows_resolve_to_the_identity_that_was_drawn() {
        let mut browser = entry_fixture(12, 1);
        let mut view = View::default();
        let id = launch_folder_terminal(&view, Path::new("/tmp"), "Only terminal");
        view.terminals.get_mut().active = None;
        view.selected_session_terminal = Some(id);
        let mut display = Terminal::new(TestBackend::new(90, 15)).unwrap();
        let mut pointer = Router::default();
        let hits = render(&mut display, &browser, &view);
        let terminal_row = hits
            .0
            .iter()
            .find(|(_, t)| t == &Target::TerminalRow(id))
            .unwrap()
            .0;
        let last = browser.visible().last().unwrap().key.clone();
        let row = event(
            Kind::Down(MouseButton::Left),
            terminal_row.x + 1,
            terminal_row.y - 1,
        );
        assert_eq!(hits.hit(row), Some(&Target::Session(last.clone())));
        assert_eq!(
            hits.hit(event(row.kind, terminal_row.x, terminal_row.y + 2)),
            Some(&Target::TerminalRow(id))
        );
        for x in [terminal_row.x - 1, terminal_row.right()] {
            assert_eq!(hits.hit(event(row.kind, x, row.row)), None);
        }
        assert_eq!(
            hits.hit(event(row.kind, row.column, terminal_row.bottom())),
            None
        );
        pointer.publish(hits, &mut view);
        browser.remove_session(&last);
        assert_eq!(pointer.target(row), Some(Target::Session(last)));
        let selected = browser.selected.clone();
        assert!(!pointer.dispatch(
            event(Kind::Moved, row.column, row.row),
            &mut browser,
            &mut view
        ));
        assert_eq!(browser.selected, selected);
        view.help = true;
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        assert_eq!(pointer.target(row), Some(Target::Barrier));
        assert_eq!(pointer.target(event(row.kind, 0, 0)), Some(Target::Barrier));
        pointer.invalidate(&mut view);
        assert_eq!(pointer.target(row), None);
    }

    #[test]
    fn attention_footer_only_activates_on_left_press() {
        let mut browser = entry_fixture(1, 1);
        let mut view = View::default();
        view.attention.enabled = true;
        let mut pointer = Router::default();
        let mut display = Terminal::new(TestBackend::new(90, 15)).unwrap();
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        assert!(!pointer.dispatch(event(Kind::Moved, 1, 14), &mut browser, &mut view));
        assert!(view.attention.enabled);
        assert!(pointer.dispatch(
            event(Kind::Down(MouseButton::Left), 1, 14),
            &mut browser,
            &mut view
        ));
        assert!(!view.attention.enabled);
    }

    #[test]
    fn terminal_drag_survives_repaint_and_ends_at_the_owner() {
        let mut browser = entry_fixture(1, 1);
        let mut view = View::default();
        let id = launch_folder_terminal(&view, Path::new("/tmp"), "Coding");
        view.toggle_drawer();
        let mut display = Terminal::new(TestBackend::new(140, 35)).unwrap();
        let mut pointer = Router::default();
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        let area = view.terminals.get_mut().area;
        assert!(area.x > 0);
        let press = event(Kind::Down(MouseButton::Left), area.x + 1, area.y + 1);
        let drag = event(Kind::Drag(MouseButton::Left), 0, 0);
        let release = event(Kind::Up(MouseButton::Left), 0, 0);
        assert!(pointer.dispatch(press, &mut browser, &mut view));
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        assert_eq!(pointer.target(drag), Some(Target::Terminal(id)));
        assert!(pointer.dispatch(drag, &mut browser, &mut view));
        assert!(pointer.dispatch(release, &mut browser, &mut view));
        assert!(!view.terminals.get_mut().mouse_pressed(id));
        assert!(!pointer.dispatch(release, &mut browser, &mut view));

        assert!(pointer.dispatch(press, &mut browser, &mut view));
        view.help = true;
        pointer.publish(render(&mut display, &browser, &view), &mut view);
        assert!(!view.terminals.get_mut().mouse_pressed(id));
        assert!(!pointer.dispatch(release, &mut browser, &mut view));
    }
}
