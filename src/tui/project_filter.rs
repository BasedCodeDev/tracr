use super::*;
use crate::browser::ProjectResult;

#[derive(Default)]
pub struct Filter {
    pub(super) query: String,
    pub(super) selected: Option<PathBuf>,
}

impl Filter {
    pub(super) fn active(&self) -> bool {
        !self.query.is_empty()
    }

    fn index(&self, rows: &[ProjectResult]) -> Option<usize> {
        match &self.selected {
            Some(root) => rows.iter().position(|project| &project.root == root),
            None => (!rows.is_empty()).then_some(0),
        }
    }
}

pub(super) fn focused(view: &View) -> bool {
    view.drawer_open
        && view.context() == 0
        && !view.workspace_actions_focused()
        && !view.modal_open()
        && view.checkout_modal().is_none()
}

pub(super) fn text_char(c: char, active: bool) -> bool {
    !c.is_control() && c != '?' && (active || !matches!(c, '/' | '`'))
}

pub(super) fn input(browser: &mut Browser, view: &mut View, event: &Event) -> bool {
    if !focused(view) {
        return false;
    }
    let active = view.project_filter.active();
    if !active
        && let Event::Key(key) = event
        && view
            .bindings
            .translate(browser, view, *key)
            .is_some_and(|mapped| {
                super::stop_session_key(KeyEvent {
                    kind: KeyEventKind::Press,
                    ..mapped
                })
            })
        && matches!(
            view.folder_child(browser),
            Some(super::FolderChild::Conversation(_))
        )
    {
        return false;
    }
    match event {
        Event::Paste(text) => {
            view.project_filter
                .query
                .extend(text.chars().filter(|c| !c.is_control()));
            view.project_filter.selected = None;
        }
        Event::Key(key) if (key.modifiers - KeyModifiers::SHIFT).is_empty() => match key.code {
            KeyCode::Char(c) if text_char(c, active) => {
                if key.kind != KeyEventKind::Release {
                    view.project_filter.query.push(c);
                    view.project_filter.selected = None;
                }
            }
            _ if !active || !key.modifiers.is_empty() => return false,
            KeyCode::Backspace => {
                if key.kind != KeyEventKind::Release {
                    view.project_filter.query.pop();
                    view.project_filter.selected = None;
                }
            }
            KeyCode::Esc => {
                if key.kind == KeyEventKind::Press {
                    view.project_filter = Filter::default();
                }
            }
            KeyCode::Enter => {
                if key.kind == KeyEventKind::Press {
                    activate(browser, view);
                }
            }
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown => {
                if key.kind != KeyEventKind::Release {
                    let rows = browser.project_results(&view.project_filter.query);
                    let current = view.project_filter.index(&rows).unwrap_or(0);
                    let page = view.folder_page_size.get().max(1);
                    let index = match key.code {
                        KeyCode::Up => current.saturating_sub(1),
                        KeyCode::Down => current.saturating_add(1),
                        KeyCode::Home => 0,
                        KeyCode::End => rows.len(),
                        KeyCode::PageUp => current.saturating_sub(page),
                        _ => current.saturating_add(page),
                    }
                    .min(rows.len().saturating_sub(1));
                    view.project_filter.selected = rows.get(index).map(|row| row.root.clone());
                }
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Delete => {}
            _ => return false,
        },
        _ => return false,
    }
    view.mouse_scroll.remove(mouse::Surface::Projects);
    true
}

pub(super) fn activate(browser: &mut Browser, view: &mut View) {
    let rows = browser.project_results(&view.project_filter.query);
    let Some(index) = view.project_filter.index(&rows) else {
        return;
    };
    let root = &rows[index].root;
    view.project_filter = Filter::default();
    view.folder_navigation.selected_child = None;
    view.folder_navigation.return_from_sessions = None;
    view.mouse_folder_top = None;
    view.mouse_scroll.remove(mouse::Surface::Folders);
    view.folder_rows_snapshot = None;
    let root = root.clone();
    browser.open_folder(root.clone());
    view.request_workspace(root);
}

pub(super) fn draw(
    frame: &mut Frame<'_>,
    area: Rect,
    browser: &Browser,
    view: &View,
    hits: &mut mouse::HitMap,
) {
    let filter = &view.project_filter;
    let rows = browser.project_results(&filter.query);
    let block = workspace_block(true).title(format!(
        "Open Workspace · Filter: {}",
        safe_text(&filter.query)
    ));
    let body = block.inner(area);
    frame.render_widget(block, area);
    let height = usize::from(body.height);
    view.folder_page_size.set(height);
    if rows.is_empty() {
        frame.render_widget(Paragraph::new("No matching projects"), body);
        return;
    }
    let selected = filter.index(&rows);
    let max = rows.len().saturating_sub(height);
    let top = view
        .mouse_scroll
        .get(mouse::Surface::Projects)
        .unwrap_or_else(|| selected.unwrap_or(0).saturating_sub(height / 2))
        .min(max);
    let content = Rect {
        width: body.width.saturating_sub(u16::from(max > 0)),
        ..body
    };
    for (line, row) in rows.iter().skip(top).take(height).enumerate() {
        let rect = Rect::new(content.x, content.y + line as u16, content.width, 1);
        let current = selected == Some(top + line);
        let name = safe_text(&row.name);
        let width = usize::from(rect.width).saturating_sub(4);
        let name = clip_folder_line(Line::raw(name), width / 2, Style::default());
        let path = path_suffix(&row.root, width.saturating_sub(name.width()));
        let mut spans = vec![Span::raw(if current { "> " } else { "  " })];
        spans.extend(name.spans);
        spans.push(Span::raw(format!("  {path}")));
        let style = if current {
            selection_style(true, view.terminal_background)
        } else {
            Style::default()
        };
        frame.render_widget(Paragraph::new(Line::from(spans)).style(style), rect);
        hits.add(rect, mouse::Target::Project(row.root.clone()));
    }
    hits.bar(
        frame,
        mouse::ListViewport::new(
            content,
            scrollbar::inside_border_track(area, body),
            mouse::Surface::Projects,
        ),
        rows.len(),
        height,
        top,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contents(browser: &Browser, view: &View) -> String {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 8)).unwrap();
        terminal
            .draw(|frame| draw_pane(frame, frame.area(), 0, browser, view))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn editing_and_cancelling_preserve_the_original_tree() {
        let mut browser = cleanup_tests::entry_fixture(1, 1);
        browser.toggle_folder_focus();
        let original = browser.folder_scope();
        let folder = browser.folder.clone();
        let selected = browser.selected.clone();
        let mut view = View::default();
        view.show_workspace_tab(0);
        view.mouse_folder_top = Some(1);
        for c in "qjn".chars() {
            assert_eq!(
                handle_key(&mut browser, &mut view, KeyCode::Char(c).into()),
                Action::Continue
            );
        }
        assert!(contents(&browser, &view).contains("No matching projects"));
        handle_key(&mut browser, &mut view, KeyCode::Enter.into());
        assert_eq!(view.project_filter.query, "qjn");
        for _ in 0..3 {
            handle_key(&mut browser, &mut view, KeyCode::Backspace.into());
        }
        assert!(!view.project_filter.active());
        handle_key(&mut browser, &mut view, KeyCode::Char('t').into());
        assert!(contents(&browser, &view).contains("> tmp  /tmp"));
        handle_key(&mut browser, &mut view, KeyCode::Esc.into());
        assert!(browser.folder_scope() == original);
        assert_eq!(browser.folder, folder);
        assert_eq!(browser.selected, selected);
        assert_eq!(view.mouse_folder_top, Some(1));
        assert_eq!(view.context(), 0);
    }

    #[test]
    fn choosing_a_single_session_result_reveals_its_root_outside_zoom() {
        let mut browser = cleanup_tests::entry_fixture(1, 1);
        browser.open_folder("/elsewhere".into());
        browser.toggle_folder_focus();
        browser.expanded.clear();
        let mut view = View::default();
        view.show_workspace_tab(0);
        handle_key(&mut browser, &mut view, KeyCode::Char('m').into());
        assert_eq!(
            handle_key(&mut browser, &mut view, KeyCode::Enter.into()),
            Action::Continue
        );
        assert!(browser.focus_root.is_none());
        assert_eq!(browser.folder, FolderFilter::Path("/tmp".into()));
        let rows = view.folder_rows(&browser);
        assert!(view.folder_selection(&browser, &rows).is_some());
        assert!(view.folder_child(&browser).is_none());
        assert!(!view.project_filter.active());
        assert_eq!(view.context(), 0);
        assert!(view.resume_selection.is_none());
    }

    #[test]
    fn physical_letters_precede_rebindings_and_modified_shortcuts_still_work() {
        let mut browser = cleanup_tests::entry_fixture(1, 1);
        let mut view = View::default();
        view.show_workspace_tab(0);
        view.bindings = bindings::Bindings::from_config(
            "config.toml".into(),
            "[keybindings]\n\"sessions.refresh\" = [\"p\", \"Alt+v\"]",
        )
        .unwrap();
        for kind in [
            KeyEventKind::Press,
            KeyEventKind::Repeat,
            KeyEventKind::Release,
        ] {
            handle_key(
                &mut browser,
                &mut view,
                KeyEvent::new_with_kind(KeyCode::Char('p'), KeyModifiers::NONE, kind),
            );
        }
        assert_eq!(view.project_filter.query, "pp");
        assert_eq!(
            handle_key(
                &mut browser,
                &mut view,
                KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT)
            ),
            Action::Refresh
        );
        handle_key(&mut browser, &mut view, KeyCode::Char('?').into());
        assert!(view.help);
        handle_key(&mut browser, &mut view, KeyCode::Char('n').into());
        assert_eq!(view.help_query, "n");
        assert!(!view.project_filter.active());
    }
}
