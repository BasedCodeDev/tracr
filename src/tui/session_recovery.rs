use super::{Action, Browser, InfoModal, View, list_index, mouse, safe_text, selection_style};
use crate::{
    domain::{FolderStatus, SessionKey, SessionSummary},
    modal, scrollbar,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    text::Line,
    widgets::{List, ListItem, ListState, Paragraph, Wrap},
};
use std::cell::Cell;

#[derive(Default)]
pub struct Picker {
    selected: Option<SessionKey>,
    relinked: Option<SessionKey>,
    offset: Cell<usize>,
    page_size: Cell<usize>,
    status: Option<String>,
}

impl Picker {
    fn rows(&self, browser: &Browser) -> Vec<SessionSummary> {
        let mut rows: Vec<_> = browser
            .catalog()
            .iter()
            .filter(|session| {
                self.relinked.as_ref() != Some(&session.key)
                    && session
                        .cwd
                        .as_ref()
                        .filter(|path| path.is_absolute())
                        .is_none_or(|path| {
                            browser.folders.get(path) == Some(&FolderStatus::Unlinked)
                        })
            })
            .cloned()
            .collect();
        crate::app::visible_sessions(&mut rows, browser.include_archived);
        rows
    }

    fn selection(&self, rows: &[SessionSummary]) -> Option<usize> {
        match self.selected.as_ref() {
            Some(key) => rows.iter().position(|row| &row.key == key),
            None => (!rows.is_empty()).then_some(0),
        }
    }

    pub(super) fn select(&mut self, browser: &Browser, key: &SessionKey) -> bool {
        if self.rows(browser).iter().any(|row| &row.key == key) {
            self.selected = Some(key.clone());
            self.status = None;
            true
        } else {
            false
        }
    }

    pub(super) fn relink_session(&self, browser: &Browser) -> Result<SessionSummary, String> {
        let rows = self.rows(browser);
        let index = self.selection(&rows).ok_or("Select a session first.")?;
        let session = browser
            .saved_session(&rows[index].key)
            .ok_or("Select a saved session first.")?;
        if let Some(reason) = super::relink_blocker(browser, &session) {
            return Err(reason);
        }
        Ok(session)
    }

    pub(super) fn relinked(&mut self, key: &SessionKey, message: String) {
        self.relinked = Some(key.clone());
        self.selected = None;
        self.status = Some(message);
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame<'_>,
        browser: &Browser,
        view: &View,
        hits: &mut mouse::HitMap,
    ) {
        let rows = self.rows(browser);
        let inner = modal::shell(frame, "Session recovery", 84, 24);
        let status = self.status.as_deref().unwrap_or_else(|| {
            if browser.loading() {
                "Looking for sessions…"
            } else if rows.is_empty() {
                "No unlinked or unknown sessions."
            } else {
                ""
            }
        });
        let status = Paragraph::new(safe_text(status)).wrap(Wrap { trim: true });
        let status_height = status
            .line_count(inner.width)
            .max(2)
            .min(usize::from(inner.height.saturating_sub(3)));
        let [list, status_area, _, hints] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(status_height as u16),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        frame.render_widget(status, status_area);
        frame.render_widget(Paragraph::new("Enter relinks · i info · Esc closes"), hints);
        let body = scrollbar::content_area(list, rows.len());
        self.page_size.set(usize::from(body.height));
        let viewport = mouse::ListViewport::new(
            body,
            scrollbar::border_track(list, body),
            mouse::Surface::SessionRecovery,
        );
        let selected = self.selection(&rows);
        let items: Vec<_> = rows
            .iter()
            .map(|session| {
                let location = session.cwd.as_deref().filter(|path| path.is_absolute());
                let label = match location {
                    Some(path) => format!("Unlinked · {} · {}", session.title, path.display()),
                    None => format!("Unknown · {}", session.title),
                };
                ListItem::new(Line::from(safe_text(&label)))
            })
            .collect();
        let style = selection_style(true, view.terminal_background);
        if hits.manual_list(frame, viewport, &items, selected, style, |i| {
            Some(mouse::Target::RecoverySession(rows[i].key.clone()))
        }) {
            return;
        }
        let mut state = ListState::default()
            .with_offset(self.offset.get())
            .with_selected(selected);
        frame.render_stateful_widget(
            List::new(items)
                .highlight_symbol("> ")
                .highlight_style(style),
            body,
            &mut state,
        );
        self.offset.set(state.offset());
        for (visible, row) in rows
            .iter()
            .skip(state.offset())
            .take(self.page_size.get())
            .enumerate()
        {
            hits.row(
                body,
                visible,
                1,
                mouse::Target::RecoverySession(row.key.clone()),
            );
        }
        hits.bar(
            frame,
            viewport,
            rows.len(),
            self.page_size.get(),
            state.offset(),
        );
    }
}

pub(super) fn handle_key(browser: &Browser, view: &mut View, key: KeyEvent) -> Action {
    if !key.modifiers.is_empty() {
        return Action::Continue;
    }
    if key.code == KeyCode::Esc {
        view.session_recovery = None;
        return Action::Continue;
    }
    let Some(picker) = view.session_recovery.as_mut() else {
        return Action::Continue;
    };
    let rows = picker.rows(browser);
    let selected = picker.selection(&rows);
    match key.code {
        KeyCode::Enter if key.kind == KeyEventKind::Press => match picker.relink_session(browser) {
            Ok(session) => {
                picker.selected = Some(session.key);
                picker.status = None;
                return Action::OpenRecoveryRelink;
            }
            Err(reason) => picker.status = Some(reason),
        },
        KeyCode::Char('i') if key.kind == KeyEventKind::Press => {
            if let Some(session) = selected.and_then(|i| browser.saved_session(&rows[i].key)) {
                view.info = Some(InfoModal::for_view(browser, view, session));
            }
        }
        KeyCode::Up
        | KeyCode::Down
        | KeyCode::Char('j' | 'k')
        | KeyCode::Home
        | KeyCode::End
        | KeyCode::PageUp
        | KeyCode::PageDown => {
            let current = selected.unwrap_or(0);
            let next = match key.code {
                KeyCode::Up | KeyCode::Char('k') => current.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    (current + 1).min(rows.len().saturating_sub(1))
                }
                _ => list_index(key.code, current, rows.len(), picker.page_size.get()),
            };
            picker.selected = rows.get(next).map(|row| row.key.clone());
            picker.status = None;
            view.mouse_scroll.remove(mouse::Surface::SessionRecovery);
        }
        _ => {}
    }
    Action::Continue
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        browser::{SourceSpec, Update},
        config::SourceConfig,
        domain::SourceId,
        tui::{Command, Modal, filtered_menu_entries, handle_key},
    };
    use serde_json::json;

    #[test]
    fn global_actions_show_recovery_candidates_without_changing_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let inaccessible = dir.path().join("inaccessible");
        let mut browser = Browser::new(vec![SourceSpec::Codex {
            binary: "codex".into(),
            source: SourceConfig {
                id: SourceId("source".into()),
                home: dir.path().to_owned(),
            },
        }]);
        browser.begin_refresh();
        let rows = [
            ("missing", Some(missing.as_path())),
            ("unknown", None),
            ("available", Some(dir.path())),
            ("restricted", Some(inaccessible.as_path())),
        ];
        browser.apply(Update::Page {
            generation: 1,
            source: 0,
            sessions: rows
                .into_iter()
                .map(|(id, cwd)| {
                    serde_json::from_value(json!({
                        "key": {"provider": "codex", "source_id": "source", "native_id": id},
                        "title": id, "cwd": cwd, "created_at": 1, "updated_at": 1,
                        "archived": false
                    }))
                    .unwrap()
                })
                .collect(),
            warnings: vec![],
        });
        browser.apply(Update::Finished {
            generation: 1,
            source: 0,
            error: None,
        });
        browser.folders.insert(missing, FolderStatus::Unlinked);
        browser.folders.insert(
            inaccessible,
            FolderStatus::Inaccessible {
                reason: "Permission denied".into(),
            },
        );
        browser.open_folder(dir.path().to_owned());
        browser.state_path = Some(dir.path().join("state.json"));
        let folder = browser.folder.clone();

        let mut view = View::default();
        view.show_workspace_tab(0);
        handle_key(&mut browser, &mut view, KeyCode::Char('?').into());
        let entries = filtered_menu_entries(&browser, &view);
        view.help_selected = entries
            .iter()
            .position(|entry| {
                entry.command == Command::OpenSessionRecovery && entry.group == "Global"
            })
            .unwrap();
        handle_key(&mut browser, &mut view, KeyCode::Enter.into());
        let Some(Modal::SessionRecovery(picker)) = view.workflow_modal() else {
            panic!("expected global session recovery");
        };
        assert_eq!(
            picker
                .rows(&browser)
                .iter()
                .map(|row| row.title.as_str())
                .collect::<Vec<_>>(),
            ["missing", "unknown"]
        );
        assert_eq!(
            handle_key(&mut browser, &mut view, KeyCode::Enter.into()),
            Action::OpenRecoveryRelink,
        );
        handle_key(&mut browser, &mut view, KeyCode::Down.into());
        assert_eq!(
            handle_key(&mut browser, &mut view, KeyCode::Enter.into()),
            Action::Continue
        );
        assert_eq!(
            view.session_recovery.as_ref().unwrap().status.as_deref(),
            Some("Relinking requires a known original folder that is not inaccessible."),
        );
        handle_key(&mut browser, &mut view, KeyCode::Char('i').into());
        assert_eq!(view.info.as_ref().unwrap().session.title, "unknown");
        handle_key(&mut browser, &mut view, KeyCode::Esc.into());
        assert!(matches!(
            view.workflow_modal(),
            Some(Modal::SessionRecovery(_))
        ));
        handle_key(&mut browser, &mut view, KeyCode::Esc.into());
        assert!(view.workflow_modal().is_none());
        assert_eq!(browser.folder, folder);
        assert_eq!(view.context(), 0);
    }
}
