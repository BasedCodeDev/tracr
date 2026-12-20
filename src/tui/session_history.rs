//! Activity's independent, per-view history section.
use super::*;
use crate::domain::SessionKey;
use ratatui::style::Stylize;
use std::cell::Cell;

#[derive(Default)]
pub(super) struct Section {
    pub(super) focused: bool,
    pub(super) selected: Option<SessionKey>,
    page: Cell<usize>,
    offset: Cell<usize>,
}

impl OpenSessionPicker {
    pub(super) fn focused_key(&self) -> Option<&SessionKey> {
        if self.history.focused {
            self.history.selected.as_ref()
        } else {
            self.selected.as_ref()
        }
    }

    pub(super) fn target<'a>(&self, rows: &'a [OpenSessionRow]) -> Option<&'a OpenSessionRow> {
        if self.history.focused {
            let key = self.history.selected.as_ref()?;
            rows.iter().find(|row| &row.session.key == key)
        } else {
            rows.get(self.selection(rows))
        }
    }
}

impl Section {
    pub(super) fn height(&self, count: usize) -> u16 {
        if count == 0 && !self.focused {
            0
        } else {
            1 + count.clamp(1, 3) as u16
        }
    }

    pub(super) fn toggle(&mut self, keys: &[SessionKey], view: &View) {
        if self.focused {
            self.focused = false;
        } else if !keys.is_empty() {
            self.focused = true;
            if self.index(keys).is_none() {
                // Keep Tab → Enter as the shortcut back to the previous session.
                let terminals = view.terminals.borrow();
                self.selected = keys
                    .iter()
                    .find(|key| terminals.session_location(key) != SessionLocation::Here)
                    .or_else(|| keys.first())
                    .cloned();
            }
        }
    }

    pub(super) fn reconcile(&mut self, keys: &[SessionKey]) {
        if self
            .selected
            .as_ref()
            .is_some_and(|key| !keys.contains(key))
        {
            self.selected = None;
        }
    }

    fn index(&self, keys: &[SessionKey]) -> Option<usize> {
        let current = self.selected.as_ref()?;
        keys.iter().position(|key| key == current)
    }

    pub(super) fn navigate(&mut self, keys: &[SessionKey], code: KeyCode) {
        if !matches!(
            code,
            KeyCode::Up
                | KeyCode::Down
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::PageUp
                | KeyCode::PageDown
        ) {
            return;
        }
        let index = self.index(keys).map_or_else(
            || {
                if code == KeyCode::End {
                    keys.len().saturating_sub(1)
                } else {
                    0
                }
            },
            |i| list_index(code, i, keys.len(), self.page.get()),
        );
        self.selected = keys.get(index).cloned();
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame<'_>,
        browser: &Browser,
        view: &View,
        hits: &mut mouse::HitMap,
        areas: (Rect, Rect),
        keys: &[SessionKey],
    ) {
        let (body, area) = areas;
        if area.is_empty() {
            return;
        }
        let [heading, list] = Layout::vertical([
            Constraint::Length(u16::from(area.height > 1)),
            Constraint::Min(0),
        ])
        .areas(area);
        let toggle = view.bindings.hint("open.section", "Tab");
        let destination = if self.focused { "Projects" } else { "History" };
        let title = format!(
            "Session history ({})   {toggle} → {destination}",
            keys.len()
        );
        frame.render_widget(Paragraph::new(title).bold().fg(Color::Cyan), heading);
        if keys.is_empty() {
            frame.render_widget(
                Paragraph::new(format!("Session closed · {toggle} to return to projects")),
                list,
            );
            return;
        }
        let list = scrollbar::content_area(list, keys.len());
        self.page.set(list.height.into());
        let metadata: BTreeMap<_, _> = browser
            .open_sessions()
            .into_iter()
            .map(|(s, status)| (s.key.clone(), (s, status)))
            .collect();
        let width = usize::from(list.width.saturating_sub(2));
        let project_width = (width / 4).min(22);
        let branch_width = if width >= 50 {
            OPEN_SESSION_WORKTREE_WIDTH + 1
        } else {
            0
        };
        let title_width = width - project_width - branch_width;
        let rows = keys
            .iter()
            .map(|key| {
                let Some((session, status)) = metadata.get(key) else {
                    return ListItem::new(safe_text(&key.native_id));
                };
                let (branch, project) =
                    open_session_labels(Some(view), browser, session.cwd.as_deref());
                let [marker, gap] =
                    session_indicator(view, view.terminals.borrow().session_location(key));
                let [status, title] = conversation_spans(
                    git_session_status_span(view, browser.display_status(key, *status)),
                    &safe_text(&session.title),
                    0,
                );
                let mut line = clip_folder_line(
                    Line::from(vec![marker, gap, status, title]),
                    title_width,
                    Style::default(),
                );
                line.push_span(" ".repeat(title_width.saturating_sub(line.width())));
                line.push_span(Span::styled(
                    ellipsize(project, project_width.saturating_sub(1)),
                    Style::default().add_modifier(Modifier::BOLD),
                ));
                if branch_width > 0 {
                    line.push_span(
                        " ".repeat((title_width + project_width).saturating_sub(line.width())),
                    );
                    line.spans.extend(branch.spans);
                }
                ListItem::new(line)
            })
            .collect::<Vec<_>>();
        let selected = self.index(keys);
        let symbol = if self.focused { "> " } else { "  " };
        let viewport = mouse::ListViewport::new(
            list,
            scrollbar::border_track(body, list),
            mouse::Surface::SessionHistory,
        )
        .with_symbol(symbol);
        let style = selection_style(self.focused, view.terminal_background);
        if hits.manual_list(frame, viewport, &rows, selected, style, |i| {
            Some(mouse::Target::HistorySession(keys[i].clone()))
        }) {
            return;
        }

        let mut state = ListState::default()
            .with_offset(self.offset.get())
            .with_selected(selected);
        frame.render_stateful_widget(
            List::new(rows)
                .highlight_symbol(symbol)
                .highlight_spacing(HighlightSpacing::Always)
                .highlight_style(style),
            list,
            &mut state,
        );
        self.offset.set(state.offset());
        hits.bar(
            frame,
            viewport,
            keys.len(),
            usize::from(list.height),
            state.offset(),
        );
        for (i, key) in keys
            .iter()
            .skip(state.offset())
            .take(usize::from(list.height))
            .enumerate()
        {
            hits.row(list, i, 1, mouse::Target::HistorySession(key.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_tracks_identity_and_requires_reselection_after_stop() {
        let browser = cleanup_tests::entry_fixture(3, 1);
        let keys: Vec<_> = browser.visible().iter().map(|s| s.key.clone()).collect();
        let mut picker = Section {
            selected: Some(keys[0].clone()),
            ..Default::default()
        };
        picker.navigate(&keys, KeyCode::Down);
        assert_eq!(picker.index(&keys), Some(1));
        assert_eq!(picker.index(&keys[1..]), Some(0));
        picker.reconcile(&keys[2..]);
        for c in ['j', 'k', 'l'] {
            picker.navigate(&keys[2..], KeyCode::Char(c));
        }
        assert!(picker.selected.is_none());
        picker.navigate(&keys[2..], KeyCode::Up);
        assert_eq!(picker.selected.as_ref(), Some(&keys[2]));
    }

    #[test]
    fn retired_history_binding_does_not_break_other_shortcuts() {
        let bindings = bindings::Bindings::from_config(
            Default::default(),
            r#"[keybindings]
"workspace.history" = ["Alt+y"]
"list.down" = ["j"]"#,
        )
        .unwrap();
        assert_eq!(bindings.hint("list.down", "Down"), "j");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn activity_tab_returns_to_previous_terminal_without_a_workspace_handoff() {
        let mut browser = cleanup_tests::entry_fixture(5, 1);
        let mut view = View::default();
        let keys: Vec<_> = browser.visible().iter().map(|s| s.key.clone()).collect();
        let command = crate::domain::LaunchCommand {
            executable: "/bin/sleep".into(),
            args: vec!["60".into()],
            cwd: std::env::current_dir().unwrap(),
            env: vec![],
        };
        for key in &keys {
            view.terminals
                .get_mut()
                .launch(&command, Some(key.clone()), key.native_id.clone())
                .unwrap();
        }
        view.terminals.get_mut().visible = true;
        assert_eq!(
            view.terminals.borrow().session_history(),
            keys.iter().rev().cloned().collect::<Vec<_>>()
        );
        browser.set_hosted_sessions(view.terminals.borrow().hosted_sessions(&browser));
        view.show_workspace_tab(1);
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Char('4'), KeyModifiers::ALT),
        );
        assert!(view.open_sessions.is_none());
        execute_command(Command::OpenSessions, &mut browser, &mut view);
        let render = |view: &View, browser: &Browser, height| {
            let mut display =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, height)).unwrap();
            display
                .draw(|frame| {
                    view.open_sessions.as_ref().unwrap().draw(
                        frame,
                        browser,
                        view,
                        &mut mouse::HitMap::default(),
                    )
                })
                .unwrap();
            display
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect::<String>()
        };
        let panel = render(&view, &browser, 28);
        assert!(panel.contains("Activity panel (5)") && panel.contains("Session history (5)"));
        assert_eq!(view.open_sessions.as_ref().unwrap().history.page.get(), 3);
        for height in [6, 7, 28] {
            let panel = render(&view, &browser, height);
            let (above, _) = panel.split_once("Session history (5)").unwrap();
            let previous_row: String = above.chars().rev().take(90).collect();
            assert!(previous_row.contains(&"─".repeat(74)));
        }
        let original = view.open_sessions.as_ref().unwrap().selected.clone();
        handle_key(&mut browser, &mut view, KeyCode::Tab.into());
        assert_eq!(
            view.open_sessions.as_ref().unwrap().focused_key(),
            Some(&keys[3])
        );
        for height in [3, 5, 6, 7] {
            assert!(render(&view, &browser, height).contains("> "));
        }
        handle_key(&mut browser, &mut view, KeyCode::End.into());
        assert_eq!(
            view.open_sessions.as_ref().unwrap().focused_key(),
            Some(&keys[0])
        );
        render(&view, &browser, 28);
        assert_eq!(view.open_sessions.as_ref().unwrap().history.offset.get(), 2);
        handle_key(&mut browser, &mut view, KeyCode::BackTab.into());
        assert_eq!(
            view.open_sessions.as_ref().unwrap().focused_key(),
            original.as_ref()
        );
        handle_key(&mut browser, &mut view, KeyCode::Tab.into());
        handle_key(&mut browser, &mut view, KeyCode::Home.into());
        assert_eq!(
            view.open_sessions.as_ref().unwrap().focused_key(),
            Some(&keys[4])
        );
        handle_key(&mut browser, &mut view, KeyCode::Down.into());
        handle_key(&mut browser, &mut view, KeyCode::Char('i').into());
        assert_eq!(view.info.as_ref().unwrap().session.key, keys[3]);
        handle_key(&mut browser, &mut view, KeyCode::Esc.into());
        assert!(workspace_transfer::outgoing(&browser, &view, keys[3].clone()).is_none());
        handle_key(&mut browser, &mut view, KeyCode::Enter.into());
        assert!(view.open_sessions.is_none());
        assert_eq!(browser.selected.as_ref(), Some(&keys[3]));
        assert_eq!(view.terminals.borrow().session_history()[..2], keys[3..5]);
        execute_command(Command::OpenSessions, &mut browser, &mut view);
        handle_key(&mut browser, &mut view, KeyCode::Tab.into());
        view.terminals.get_mut().shutdown().await;
        handle_key(&mut browser, &mut view, KeyCode::Enter.into());
        assert!(view.open_sessions.as_ref().unwrap().focused_key().is_none());
    }
}
