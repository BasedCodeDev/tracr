use super::{Browser, KeyCode, KeyEvent, KeyEventKind, mouse};
use crate::error_dialog::ErrorDialog;
use crate::working_changes::{self, Entry, Extent, File, Group};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Paragraph, Wrap},
};
use std::{
    cell::Cell,
    path::{Path, PathBuf},
};
use tokio::task::JoinHandle;
use unicode_width::UnicodeWidthStr;

pub(super) type FileKey = PathBuf;

struct Diff {
    group: Group,
    task: Option<JoinHandle<Result<String, String>>>,
    result: Option<Result<String, String>>,
    scroll: u16,
    limit: Cell<u16>,
}

impl Diff {
    fn request(root: &Path, entry: Entry, scroll: u16) -> Self {
        let root = root.to_owned();
        Self {
            group: entry.group,
            task: Some(tokio::spawn(async move {
                working_changes::diff(&root, &entry).await
            })),
            result: None,
            scroll,
            limit: Cell::new(0),
        }
    }
}

impl Drop for Diff {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

struct Files {
    root: PathBuf,
    revision: u64,
    task: Option<JoinHandle<Result<Vec<File>, String>>>,
    result: Option<Result<Vec<File>, String>>,
}

impl Files {
    fn new(root: PathBuf, browser: &Browser) -> Self {
        let mut files = Self {
            root,
            revision: 0,
            task: None,
            result: None,
        };
        files.reload(browser);
        files
    }

    fn needs_reload(&self, browser: &Browser) -> bool {
        self.revision != browser.worktree_status_revision(&self.root)
    }

    fn reload(&mut self, browser: &Browser) {
        self.revision = browser.worktree_status_revision(&self.root);
        if let Some(task) = self.task.take() {
            task.abort();
        }
        let root = self.root.clone();
        self.task = Some(tokio::spawn(
            async move { working_changes::read(&root).await },
        ));
    }

    fn ready(&self, browser: &Browser) -> bool {
        self.needs_reload(browser) || self.task.as_ref().is_some_and(JoinHandle::is_finished)
    }

    async fn tick(&mut self, browser: &Browser) -> bool {
        if self.needs_reload(browser) {
            self.reload(browser);
        }
        if !self.task.as_ref().is_some_and(JoinHandle::is_finished) {
            return false;
        }
        self.result = Some(
            self.task
                .take()
                .unwrap()
                .await
                .unwrap_or_else(|error| Err(error.to_string())),
        );
        true
    }

    fn entries(&self) -> Result<&[File], &str> {
        match self.result.as_ref() {
            None => Err("Loading working changes…"),
            Some(Ok(entries)) if entries.is_empty() => Err("Clean — no uncommitted changes"),
            Some(Ok(entries)) => Ok(entries),
            Some(Err(error)) => Err(error),
        }
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

pub struct Dialog {
    files: Files,
    pub(super) dialog: ErrorDialog,
}

impl Dialog {
    pub(super) fn new(root: PathBuf, browser: &Browser) -> Self {
        let files = Files::new(root, browser);
        let dialog = ErrorDialog::information("Working changes", Self::body(&files));
        Self { files, dialog }
    }

    fn body(files: &Files) -> String {
        let mut body = crate::browser::safe_text(&files.root.to_string_lossy());
        match files.entries() {
            Ok(entries) => {
                body.push_str("\n\nPath\tState\tChanges");
                for file in entries {
                    body.push('\n');
                    body.push_str(&overview_cells(file).join("\t"));
                }
            }
            Err(status) => {
                body.push_str("\n\n");
                body.push_str(status);
            }
        }
        body
    }

    pub(super) fn draw(&self, frame: &mut Frame<'_>, hint: &dyn Fn(&str) -> String) {
        let Ok(files) = self.files.entries() else {
            return self.dialog.draw_with_animation(frame, None, hint);
        };
        self.dialog.draw_with_body(frame, hint, |frame, area| {
            frame.render_widget(
                Line::raw(crate::browser::safe_text(
                    &self.files.root.to_string_lossy(),
                )),
                area,
            );
            let (header, body) = table_areas(below(area));
            let table = FileTable::new(files, body, 0);
            frame.render_widget(
                Line::styled(table.header, Style::default().add_modifier(Modifier::BOLD)),
                header,
            );
            let lines = table
                .rows
                .into_iter()
                .map(|(_, _, text)| Line::raw(text))
                .collect::<Vec<_>>();
            self.dialog.scroll_limit.set(crate::scrollbar::paragraph(
                frame,
                body,
                Paragraph::new(lines),
                self.dialog.scroll,
            ));
        });
    }

    pub(super) fn ready(&self, browser: &Browser) -> bool {
        self.files.ready(browser)
            || self
                .dialog
                .copy_task
                .as_ref()
                .is_some_and(JoinHandle::is_finished)
    }

    pub(super) async fn tick(&mut self, browser: &Browser) {
        if self.files.tick(browser).await {
            self.dialog.set_body(Self::body(&self.files));
        }
        self.dialog.tick().await;
    }

    pub(super) fn refresh(&mut self, browser: &Browser) {
        self.files.reload(browser);
    }
}

pub struct Pane {
    files: Files,
    selected: Option<FileKey>,
    diff: Option<Diff>,
    top: Cell<usize>,
    page: Cell<usize>,
    follow_selection: Cell<bool>,
}

impl Pane {
    pub(super) fn new(root: PathBuf, browser: &Browser) -> Self {
        Self {
            files: Files::new(root, browser),
            selected: None,
            diff: None,
            top: Cell::new(0),
            page: Cell::new(1),
            follow_selection: Cell::new(true),
        }
    }

    pub(super) fn root(&self) -> &Path {
        &self.files.root
    }

    pub(super) fn ready(&self, browser: &Browser) -> bool {
        self.files.ready(browser)
            || self
                .diff
                .as_ref()
                .and_then(|diff| diff.task.as_ref())
                .is_some_and(JoinHandle::is_finished)
    }

    pub(super) async fn tick(&mut self, browser: &Browser) {
        if self.files.needs_reload(browser)
            && let Some(diff) = &mut self.diff
            && let Some(task) = diff.task.take()
        {
            task.abort();
        }
        if self.files.tick(browser).await {
            if self.selected_file().is_none() {
                self.diff = None;
                self.selected = self.entries().first().map(|file| file.path.clone());
                self.follow_selection.set(true);
            }
            if let Some(diff) = self.diff.take() {
                self.diff = self.selected_file().and_then(|file| {
                    let entry = file
                        .patches
                        .iter()
                        .find(|entry| entry.group == diff.group)?;
                    Some(Diff::request(self.root(), entry.clone(), diff.scroll))
                });
            }
        }
        if let Some(diff) = &mut self.diff
            && diff.task.as_ref().is_some_and(JoinHandle::is_finished)
        {
            diff.result = Some(
                diff.task
                    .take()
                    .unwrap()
                    .await
                    .unwrap_or_else(|error| Err(error.to_string())),
            );
        }
    }

    fn entries(&self) -> &[File] {
        self.files.entries().unwrap_or_default()
    }

    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.entries()
            .iter()
            .position(|entry| *selected == entry.path)
    }

    fn selected_file(&self) -> Option<&File> {
        self.entries().get(self.selected_index()?)
    }

    pub(super) fn open(&mut self, file: FileKey) -> bool {
        if self.diff.is_some() {
            return false;
        }
        let Some(entry) = self
            .entries()
            .iter()
            .find(|entry| file == entry.path)
            .and_then(|file| file.patches.first())
            .cloned()
        else {
            return false;
        };
        self.selected = Some(file);
        self.diff = Some(Diff::request(self.root(), entry, 0));
        self.follow_selection.set(true);
        true
    }

    pub(super) fn showing_diff(&self) -> bool {
        self.diff.is_some()
    }

    pub(super) fn scroll_to(&mut self, top: usize) {
        if let Some(diff) = &mut self.diff {
            diff.scroll = top.min(usize::from(diff.limit.get())) as u16;
        } else {
            self.top.set(top);
            self.follow_selection.set(false);
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        let code = key.code;
        if key.kind == KeyEventKind::Release {
            return false;
        }
        if matches!(code, KeyCode::Esc | KeyCode::Backspace) && self.diff.is_some() {
            if key.kind == KeyEventKind::Press {
                self.diff = None;
                self.follow_selection.set(true);
            }
            return true;
        }
        if matches!(code, KeyCode::Left | KeyCode::Right)
            && let Some(diff) = &self.diff
            && let Some(file) = self.selected_file()
            && file.patches.len() > 1
        {
            if key.kind == KeyEventKind::Press {
                let current = file
                    .patches
                    .iter()
                    .position(|p| p.group == diff.group)
                    .unwrap_or(0);
                let count = file.patches.len();
                let step = if code == KeyCode::Right { 1 } else { count - 1 };
                let entry = file.patches[(current + step) % count].clone();
                self.diff = Some(Diff::request(self.root(), entry, 0));
            }
            return true;
        }
        if code == KeyCode::Enter {
            if key.kind == KeyEventKind::Press
                && let Some(file) = self.selected.clone()
            {
                self.open(file);
            }
            return true;
        }
        let page = self.page.get().saturating_sub(1).max(1);
        if let Some(diff) = &mut self.diff {
            let previous = usize::from(diff.scroll.min(diff.limit.get()));
            let Some(next) = movement(code, previous, page, usize::from(diff.limit.get())) else {
                return false;
            };
            diff.scroll = next as u16;
            return true;
        }
        let Some(next) = movement(
            code,
            self.selected_index().unwrap_or(0),
            page,
            self.entries().len().saturating_sub(1),
        ) else {
            return false;
        };
        self.selected = self.entries().get(next).map(|file| file.path.clone());
        self.follow_selection.set(true);
        true
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        focused: bool,
        hits: &mut mouse::HitMap,
    ) {
        if area.is_empty() {
            return;
        }
        let page = usize::from(area.height);
        self.page.set(page);
        if let Some(diff) = &self.diff {
            let text = match diff.result.as_ref() {
                None => "Loading diff…",
                Some(Ok(patch)) if patch.is_empty() => "No patch available for this file.",
                Some(Ok(patch)) => patch,
                Some(Err(error)) => error,
            };
            let mut label = group_name(diff.group).to_owned();
            if let Some(file) = self.selected_file() {
                if file.patches.len() > 1 {
                    label.push_str(" (←/→ switch patch)");
                }
                label.push_str(" · ");
                label.push_str(&crate::browser::safe_text(&file.path.to_string_lossy()));
            }
            frame.render_widget(
                Line::styled(label, Style::default().add_modifier(Modifier::BOLD)),
                area,
            );
            let body = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
            self.page.set(usize::from(body.height));
            let controls = crate::modal::collect_controls(|| {
                let paragraph = Paragraph::new(text).wrap(Wrap { trim: false });
                diff.limit.set(crate::scrollbar::paragraph(
                    frame,
                    body,
                    paragraph,
                    diff.scroll,
                ));
            });
            for (rect, control) in controls {
                if let crate::modal::Control::Scroll(metrics) = control {
                    hits.surface(rect, mouse::Surface::WorkingChanges, metrics);
                }
            }
            return;
        }
        let entries = match self.files.entries() {
            Ok(entries) => entries,
            Err(status) => return crate::commit_info::draw_placeholder(frame, area, status),
        };
        let selected = self.selected_index();
        let (header, area) = table_areas(area);
        let page = usize::from(area.height);
        self.page.set(page);
        let table = FileTable::new(entries, area, 2);
        frame.render_widget(
            Line::styled(
                format!("  {}", table.header),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            header,
        );
        let rows = table.rows;
        let body = crate::scrollbar::content_area(area, rows.len());
        let mut top = self.top.get().min(rows.len().saturating_sub(page));
        if self.follow_selection.get()
            && let Some(index) = selected
        {
            let start = rows.partition_point(|(file, _, _)| *file < index);
            let end = rows.partition_point(|(file, _, _)| *file <= index);
            top = top.max(end.saturating_sub(page)).min(start);
        }
        self.top.set(top);
        for (i, (index, line, text)) in rows.iter().enumerate().skip(top).take(page) {
            let rect = Rect::new(body.x, body.y + (i - top) as u16, body.width, 1);
            let style = if selected == Some(*index) {
                if focused {
                    Style::default().fg(Color::Black).bg(Color::Cyan)
                } else {
                    Style::default().add_modifier(Modifier::BOLD)
                }
            } else {
                Style::default()
            };
            let prefix = if *line == 0 && selected == Some(*index) {
                "> "
            } else {
                "  "
            };
            frame.render_widget(Paragraph::new(format!("{prefix}{text}")).style(style), rect);
            hits.add(
                rect,
                mouse::Target::WorkingChange(self.root().to_owned(), entries[*index].path.clone()),
            );
        }
        let track = crate::scrollbar::border_track(area, body);
        hits.bar(
            frame,
            mouse::ListViewport::new(body, track, mouse::Surface::WorkingChanges),
            rows.len(),
            page,
            top,
        );
    }
}

fn movement(code: KeyCode, current: usize, page: usize, max: usize) -> Option<usize> {
    Some(match code {
        KeyCode::Up | KeyCode::Char('k') => current.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => (current + 1).min(max),
        KeyCode::PageUp => current.saturating_sub(page),
        KeyCode::PageDown => (current + page).min(max),
        KeyCode::Home => 0,
        KeyCode::End => max,
        _ => return None,
    })
}

fn group_name(group: Group) -> &'static str {
    match group {
        Group::Staged => "Staged",
        Group::Unstaged => "Unstaged",
        Group::Untracked => "Untracked",
    }
}

fn overview_cells(file: &File) -> [String; 3] {
    let safe_path = |path: &Path| crate::browser::safe_text(&path.to_string_lossy());
    let mut label = String::new();
    if let Some(source) = file
        .patches
        .iter()
        .find_map(|entry| entry.source.as_deref())
    {
        label.push_str(&safe_path(source));
        label.push_str(" → ");
    }
    label.push_str(&safe_path(&file.path));
    let groups: Vec<_> = file
        .patches
        .iter()
        .map(|entry| group_name(entry.group))
        .collect();
    let changes = match file.extent {
        Extent::Lines(added, deleted) => format!("+{added} −{deleted}"),
        Extent::Binary => "Binary".into(),
        Extent::Repository => "Git repository".into(),
        Extent::Unavailable => "Extent unavailable".into(),
    };
    [label, groups.join(", "), changes]
}

fn below(area: Rect) -> Rect {
    Rect::new(
        area.x,
        area.y.saturating_add(1),
        area.width,
        area.height.saturating_sub(1),
    )
}

fn table_areas(area: Rect) -> (Rect, Rect) {
    (
        Rect {
            height: area.height.min(1),
            ..area
        },
        below(area),
    )
}

struct FileTable {
    header: String,
    rows: Vec<(usize, usize, String)>,
}

impl FileTable {
    fn new(files: &[File], area: Rect, prefix: u16) -> Self {
        let cells: Vec<_> = files.iter().map(overview_cells).collect();
        let layout = |width: u16| {
            let available = usize::from(width.saturating_sub(prefix + 2));
            let preferred = |col: usize, minimum: usize| {
                cells
                    .iter()
                    .map(|row| row[col].width())
                    .max()
                    .unwrap_or(0)
                    .max(minimum)
            };
            let changes = preferred(2, 7).min((available / 3).max(7));
            let state =
                preferred(1, 5).min(available.saturating_sub(changes + available / 3).max(5));
            let path = available.saturating_sub(state + changes).max(4);
            let format_row = |name: &str, status: &str, extent: &str| {
                format!(
                    "{}{} {}{} {}",
                    name,
                    " ".repeat(path.saturating_sub(name.width())),
                    status,
                    " ".repeat(state.saturating_sub(status.width())),
                    extent
                )
            };
            let mut rows = Vec::new();
            for (index, row) in cells.iter().enumerate() {
                let columns = std::array::from_fn::<_, 3, _>(|i| {
                    crate::info_content::wrap(&row[i], [path, state, changes][i])
                });
                for line in 0..columns.iter().map(Vec::len).max().unwrap_or(0) {
                    let cell = |i: usize| columns[i].get(line).map(String::as_str).unwrap_or("");
                    rows.push((index, line, format_row(cell(0), cell(1), cell(2))));
                }
            }
            Self {
                header: format_row("Path", "State", "Changes"),
                rows,
            }
        };
        let table = layout(area.width);
        let body = crate::scrollbar::content_area(area, table.rows.len());
        if body.width == area.width {
            table
        } else {
            layout(body.width)
        }
    }
}
