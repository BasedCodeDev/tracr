use super::{block, list_index, mouse, safe_text, selection_style};
use crate::{
    inline_terminal::Manager,
    modal,
    project_transcripts::{Catalog, Record},
    scrollbar,
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::Line,
    widgets::{List, ListItem, ListState, Padding, Paragraph, Wrap},
};
use std::{cell::Cell, collections::BTreeMap, path::Path};

pub(super) struct Picker {
    pub(super) rows: Vec<Record>,
    pub(super) selected: usize,
    offset: Cell<usize>,
    page_size: Cell<usize>,
}

impl Picker {
    pub(super) fn new(catalog: Catalog, preferred: Option<&Path>, checkout: &Path) -> Self {
        let selected = preferred
            .and_then(|path| catalog.rows.iter().position(|row| row.path == path))
            .or_else(|| {
                catalog
                    .rows
                    .iter()
                    .position(|row| row.checkout.root == checkout)
            })
            .unwrap_or_default();
        Self {
            rows: catalog.rows,
            selected,
            offset: Default::default(),
            page_size: Default::default(),
        }
    }

    pub(super) fn move_selection(&mut self, code: KeyCode) {
        self.selected = match code {
            KeyCode::Up | KeyCode::Char('k') => self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                (self.selected + 1).min(self.rows.len().saturating_sub(1))
            }
            _ => list_index(code, self.selected, self.rows.len(), self.page_size.get()),
        };
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame<'_>,
        background: Option<[u8; 3]>,
        hits: &mut mouse::HitMap,
    ) {
        let area = frame.area();
        if area.width < 12 || area.height < 4 {
            frame.render_widget(
                ratatui::widgets::Paragraph::new("tracr: enlarge terminal"),
                area,
            );
            return;
        }
        let title = "Shared transcripts — Enter reads · r refreshes · Esc closes";
        let popup = Rect::new(
            area.x + 1,
            area.y + 1,
            area.width.saturating_sub(2),
            area.height.saturating_sub(2).min(24),
        );
        let border = block(title, true).padding(Padding::right(1));
        let body = border.inner(popup);
        self.page_size.set(usize::from(body.height) / 2);
        crate::modal::clear_popup(frame, popup);
        let items: Vec<_> = self
            .rows
            .iter()
            .map(|row| {
                ListItem::new(vec![
                    Line::from(safe_text(&row.title)),
                    Line::from(safe_text(&format!(
                        "{} · {}",
                        row.branch,
                        row.checkout.root.display()
                    ))),
                ])
            })
            .collect();
        let lines = scrollbar::ListLines::new(&items);
        let viewport = mouse::ListViewport::new(
            body,
            scrollbar::inside_border_track(popup, block("", true).inner(popup)),
            mouse::Surface::ProjectTranscripts,
        );
        if hits
            .offsets
            .get(mouse::Surface::ProjectTranscripts)
            .is_some()
        {
            frame.render_widget(border.clone(), popup);
        }
        let selection_style = selection_style(true, background);
        if hits.manual_list(
            frame,
            viewport,
            &items,
            Some(self.selected),
            selection_style,
            |i| Some(mouse::Target::ProjectTranscript(self.rows[i].path.clone())),
        ) {
            return;
        }
        let mut state = ListState::default()
            .with_offset(self.offset.get())
            .with_selected(Some(self.selected));
        frame.render_stateful_widget(
            List::new(items)
                .block(border)
                .highlight_symbol("> ")
                .highlight_style(selection_style),
            popup,
            &mut state,
        );
        self.offset.set(state.offset());
        for (visible, row) in self
            .rows
            .iter()
            .skip(state.offset())
            .take(usize::from(body.height) / 2)
            .enumerate()
        {
            hits.row(
                body,
                visible * 2,
                2,
                mouse::Target::ProjectTranscript(row.path.clone()),
            );
        }
        hits.bar(
            frame,
            viewport,
            lines.total(),
            usize::from(body.height),
            lines.top(state.offset()),
        );
    }
}

#[derive(Default)]
pub struct Drafts(BTreeMap<u64, Draft>);

impl Drafts {
    pub(super) fn open(&mut self, id: u64, text: String) {
        // The generated prefix uses JSON quoting for the path. Also escape any
        // remaining terminal controls so unusual path names stay plain text.
        self.0.insert(
            id,
            Draft {
                text: safe_text(&text),
                caret: 0,
                visible: true,
                message: None,
            },
        );
    }

    pub(super) fn remove(&mut self, id: u64) {
        self.0.remove(&id);
    }

    pub(super) fn for_terminal(&self, id: u64) -> Option<&Draft> {
        self.0.get(&id)
    }

    /// Handle the draft for the displayed terminal before ordinary terminal input.
    pub(super) fn input(&mut self, terminals: &mut Manager, event: &Event) -> bool {
        let Some(id) = terminals.active else {
            return false;
        };
        let Some(draft) = self.0.get_mut(&id) else {
            return false;
        };
        if let Event::Key(key) = event
            && key.code == KeyCode::F(2)
            && key.modifiers == KeyModifiers::NONE
        {
            if key.kind == KeyEventKind::Press {
                draft.visible = !draft.visible;
                draft.message = None;
            }
            return true;
        }
        if !draft.visible {
            return false;
        }
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.kind == KeyEventKind::Press && key.code == KeyCode::Esc {
                    self.remove(id);
                } else if key.code == KeyCode::Char('p') && key.modifiers == KeyModifiers::CONTROL {
                    if key.kind == KeyEventKind::Press {
                        match terminals.paste_prepared_draft(id, &draft.text) {
                            Ok(true) => self.remove(id),
                            Ok(false) if draft.text.trim().is_empty() => {
                                draft.message = Some("Enter some draft text to paste.".into());
                            }
                            Ok(false) => {
                                draft.message = Some("The session is unavailable for paste. Press F2 to finish setup in Codex, then F2 to return.".into());
                            }
                            Err(error) => {
                                draft.message = Some(format!("Could not paste the draft: {error}"))
                            }
                        }
                    }
                } else if modal::edit(&mut draft.text, &mut draft.caret, *key) {
                    draft.message = None;
                }
            }
            Event::Paste(text) => {
                let text: String = text
                    .chars()
                    .map(|c| if c.is_whitespace() { ' ' } else { c })
                    .collect();
                let text = safe_text(&text);
                draft.text.insert_str(draft.caret, &text);
                draft.caret += text.len();
                draft.message = None;
            }
            Event::Key(_) => (),
            _ => return false,
        }
        true
    }
}

pub(super) struct Draft {
    text: String,
    caret: usize,
    pub(super) visible: bool,
    message: Option<String>,
}

impl Draft {
    pub(super) fn draw(&self, frame: &mut Frame<'_>) {
        let inner = modal::shell(frame, "Continue transcript — unsent draft", 90, 11);
        let [field, message, hints] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(2),
            Constraint::Length(2),
        ])
        .areas(inner);
        modal::text_field(frame, field, "Prompt", &self.text, self.caret, true, true);
        frame.render_widget(
            Paragraph::new(safe_text(self.message.as_deref().unwrap_or(
                "Review or edit the draft, then paste it into Codex. Submit there when ready.",
            )))
            .wrap(Wrap { trim: true }),
            message,
        );
        frame.render_widget(
            Paragraph::new("Ctrl+P Paste into Codex · F2 Show Codex · Esc Discard draft")
                .wrap(Wrap { trim: true }),
            hints,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::LaunchCommand;
    use crossterm::event::KeyEvent;
    use std::{
        fs, thread,
        time::{Duration, Instant},
    };

    #[test]
    fn reviewed_draft_waits_for_negotiation_and_leaves_submission_to_the_user() {
        let scratch = tempfile::tempdir().unwrap();
        let mut terminals = Manager::default();
        terminals
            .launch(
                &LaunchCommand {
                    executable: "python3".into(),
                    args: vec![
                        "-c".into(),
                        r#"
import os, tty
tty.setraw(0)
open('ready', 'w').close()
assert os.read(0, 1) == b's'
os.write(1, b'\x1b[?2004h')
with open('input', 'wb', buffering=0) as log:
    while True:
        log.write(os.read(0, 1))
"#
                        .into(),
                    ],
                    cwd: scratch.path().into(),
                    env: Vec::new(),
                },
                None,
                "test".into(),
            )
            .unwrap();
        let id = terminals.active.unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !scratch.path().join("ready").exists() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        let mut drafts = Drafts::default();
        drafts.open(id, "Transcript reference".into());
        let pressed = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
        let paste = pressed(KeyCode::Char('p'), KeyModifiers::CONTROL);
        let toggle = pressed(KeyCode::F(2), KeyModifiers::NONE);
        let enter = pressed(KeyCode::Enter, KeyModifiers::NONE);
        assert!(drafts.input(&mut terminals, &enter));
        assert!(drafts.input(&mut terminals, &paste));
        assert!(drafts.for_terminal(id).unwrap().message.is_some());
        assert!(!scratch.path().join("input").exists());

        assert!(drafts.input(&mut terminals, &toggle));
        assert!(!drafts.input(&mut terminals, &enter));
        // Complete the fake terminal startup while the draft is parked.
        terminals
            .input(&pressed(KeyCode::Char('s'), KeyModifiers::NONE))
            .unwrap();
        assert!(drafts.input(&mut terminals, &toggle));
        assert!(drafts.input(&mut terminals, &Event::Paste("Review ".into())));
        let deadline = Instant::now() + Duration::from_secs(3);
        while drafts.for_terminal(id).is_some() {
            terminals.poll();
            assert!(drafts.input(&mut terminals, &paste));
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        let input = scratch.path().join("input");
        let expected = b"\x1b[200~Review Transcript reference\x1b[201~";
        let wait_for_input = |length| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let bytes = fs::read(&input).unwrap_or_default();
                if bytes.len() >= length {
                    return bytes;
                }
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(10));
            }
        };
        assert_eq!(wait_for_input(expected.len()), expected);
        assert!(
            !terminals
                .paste_prepared_draft(id + 1, "Wrong terminal")
                .unwrap()
        );
        assert!(!terminals.paste_prepared_draft(id, "control\r").unwrap());

        drafts.open(id, "Cancelled draft".into());
        assert!(drafts.input(&mut terminals, &pressed(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(drafts.for_terminal(id).is_none());
        assert!(!drafts.input(&mut terminals, &enter));
        terminals.input(&enter).unwrap();
        assert_eq!(
            wait_for_input(expected.len() + 1),
            [expected.as_slice(), b"\r"].concat()
        );
    }
}
