use super::{block, list_index, mouse, safe_text, selection_style};
use crate::{
    project_transcripts::{Catalog, Record},
    scrollbar,
};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::Rect,
    text::Line,
    widgets::{List, ListItem, ListState, Padding},
};
use std::{cell::Cell, path::Path};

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
