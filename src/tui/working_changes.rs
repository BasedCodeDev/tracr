use super::{Browser, KeyCode, KeyEvent, KeyEventKind, mouse};
use crate::error_dialog::ErrorDialog;
use crate::working_changes::{self, Entry, Extent, File, Group};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use std::{
    cell::Cell,
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use tokio::task::JoinHandle;
use unicode_width::UnicodeWidthStr;

pub(super) const TITLE: &str = "Working changes";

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
    rows: Vec<TreeRow>,
    order: Vec<usize>,
    root: PathBuf,
    revision: u64,
    task: Option<JoinHandle<Result<Vec<File>, String>>>,
    result: Option<Result<Vec<File>, String>>,
}

impl Files {
    fn new(root: PathBuf, browser: &Browser) -> Self {
        let mut files = Self {
            rows: Vec::new(),
            order: Vec::new(),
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
        self.rows = tree(self.entries().unwrap_or_default());
        self.order = self.rows.iter().filter_map(|row| row.file).collect();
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
    pub(super) pane: Pane,
    pub(super) dialog: ErrorDialog,
}

impl Dialog {
    pub(super) fn new(root: PathBuf, browser: &Browser) -> Self {
        let pane = Pane::new(root, browser);
        let dialog = ErrorDialog::information(TITLE, Self::body(&pane.files));
        Self { pane, dialog }
    }

    fn body(files: &Files) -> String {
        let mut body = crate::browser::safe_text(&files.root.to_string_lossy());
        match files.entries() {
            Ok(entries) => {
                body.push_str("\n\nPath\tState\tChanges");
                for file in entries {
                    body.push('\n');
                    body.push_str(
                        &[full_path(file), state_label(file), extent_label(file)].join("\t"),
                    );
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
        let width = frame.area().width.min(112);
        let path = self.pane.header_path(width);
        self.dialog.draw_with_body(
            frame,
            &|s| hint(&s.replace("↑/↓ scroll", "↑/↓ select file")),
            width,
            Some(&path),
            |frame, area| self.pane.draw_tree(frame, area, true, None),
        );
    }

    pub(super) fn ready(&self, browser: &Browser) -> bool {
        self.pane.files.ready(browser)
            || self
                .dialog
                .copy_task
                .as_ref()
                .is_some_and(JoinHandle::is_finished)
    }

    pub(super) async fn tick(&mut self, browser: &Browser) {
        if self.pane.files.tick(browser).await {
            self.pane.ensure_selection();
            self.dialog.set_body(Self::body(&self.pane.files));
        }
        self.dialog.tick().await;
    }

    pub(super) fn refresh(&mut self, browser: &Browser) {
        self.pane.files.reload(browser);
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

    pub(super) fn header_path(&self, width: u16) -> String {
        let root = self.root();
        let path = dirs::home_dir()
            .and_then(|home| root.strip_prefix(home).ok())
            .map_or_else(
                || clean(root),
                |relative| {
                    if relative.as_os_str().is_empty() {
                        "~".to_owned()
                    } else {
                        clean(&Path::new("~").join(relative))
                    }
                },
            );
        // Reserve both corners, a space on either side of each title, and one border cell.
        let available = usize::from(width).saturating_sub(7);
        compact_middle(&path, available.saturating_sub(TITLE.width()).max(1), 0)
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
                self.ensure_selection();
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

    fn ensure_selection(&mut self) {
        if self.files.entries().is_ok() && self.selected_file().is_none() {
            self.selected = self
                .files
                .order
                .first()
                .map(|&i| self.entries()[i].path.clone());
            self.follow_selection.set(true);
        }
    }

    pub(super) fn select(&mut self, path: FileKey) {
        if self.entries().iter().any(|f| f.path == path) {
            self.selected = Some(path);
            self.follow_selection.set(true);
        }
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
            self.selected_index()
                .and_then(|i| self.files.order.iter().position(|&j| i == j))
                .unwrap_or(0),
            page,
            self.entries().len().saturating_sub(1),
        ) else {
            return false;
        };
        self.selected = self
            .files
            .order
            .get(next)
            .map(|&i| self.entries()[i].path.clone());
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
        self.draw_tree(frame, area, focused, Some(hits));
    }

    fn draw_tree(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        focused: bool,
        mut hits: Option<&mut mouse::HitMap>,
    ) {
        let entries = match self.files.entries() {
            Ok(files) => files,
            Err(status) => return crate::commit_info::draw_placeholder(frame, area, status),
        };
        let detail = self.selected_file().map(full_path).unwrap_or_default();
        let detail = Paragraph::new(detail).wrap(Wrap { trim: false });
        let height = (detail.line_count(area.width) as u16).min(area.height.saturating_sub(2));
        let table = Rect {
            height: area.height - height,
            ..area
        };
        frame.render_widget(
            detail,
            Rect::new(area.x, table.bottom(), area.width, height),
        );
        let (header, area) = table_areas(table);
        let rows = &self.files.rows;
        let body = crate::scrollbar::content_area(area, rows.len());
        let width = usize::from(body.width);
        let changes = rows
            .iter()
            .map(|r| r.changes.width())
            .max()
            .unwrap_or(7)
            .max(7)
            .min(width.saturating_sub(15).max(7));
        let state = entries
            .iter()
            .map(|f| state_label(f).width())
            .max()
            .unwrap_or(5)
            .max(5)
            .min((width.saturating_sub(changes + 8) / 2).max(5));
        let name = width.saturating_sub(state + changes + 6);
        let header_text = format!(
            "  {:name$}  {:state$}  {:>changes$}",
            "Path", "State", "Changes"
        );
        frame.render_widget(
            Line::styled(header_text, Style::default().add_modifier(Modifier::BOLD)),
            header,
        );
        let page = usize::from(body.height);
        self.page.set(page);
        let selected = self.selected_index();
        let max = rows.len().saturating_sub(page);
        let mut top = self.top.get().min(max);
        if self.follow_selection.get()
            && let Some(i) = rows
                .iter()
                .position(|r| r.file.is_some() && r.file == selected)
        {
            top = top.min(i).max((i + 1).saturating_sub(page));
        }
        self.top.set(top);
        if hits.is_none() {
            crate::scrollbar::report(area, top.min(65535) as u16, max.min(65535) as u16);
        }
        for (y, row) in rows.iter().skip(top).take(page).enumerate() {
            let rect = Rect::new(body.x, body.y + y as u16, body.width, 1);
            let active = row.file.is_some() && row.file == selected;
            // Directory totals can use the space normally reserved for staging labels.
            let change_width = if row.file.is_none() {
                changes.max(row.changes.width().min(width.saturating_sub(9)))
            } else {
                changes
            };
            let path_width = if row.file.is_none() {
                width.saturating_sub(change_width + 4)
            } else {
                name
            };
            let guide = compact(&row.guide, path_width.saturating_sub(5));
            let title = compact(&row.title, path_width.saturating_sub(guide.width()));
            let style = if active && focused {
                Style::default().add_modifier(Modifier::REVERSED)
            } else if row.file.is_none() || active {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let mut spans = vec![
                Span::raw(if active { "> " } else { "  " }),
                Span::styled(guide.clone(), Style::default().add_modifier(Modifier::DIM)),
                Span::styled(title.clone(), style),
                Span::raw(" ".repeat(path_width.saturating_sub(title.width() + guide.width()) + 2)),
            ];
            let mut state_used = 0;
            if let Some(i) = row.file {
                let short = state_label(&entries[i]).width() > state;
                for (n, p) in entries[i].patches.iter().enumerate() {
                    let (label, color) = match p.group {
                        Group::Staged => (if short { "S" } else { "Staged" }, Color::Cyan),
                        Group::Unstaged => (if short { "U" } else { "Unstaged" }, Color::Yellow),
                        Group::Untracked => (if short { "?" } else { "Untracked" }, Color::Magenta),
                    };
                    if n > 0 {
                        spans.push(Span::raw(", "));
                        state_used += 2;
                    }
                    spans.push(Span::styled(label, Style::default().fg(color)));
                    state_used += label.len();
                }
            }
            let change = compact(&row.changes, change_width);
            spans.push(Span::raw(" ".repeat(
                (if row.file.is_some() {
                    state.saturating_sub(state_used) + 2
                } else {
                    0
                }) + change_width.saturating_sub(change.width()),
            )));
            for (i, word) in change.split_whitespace().enumerate() {
                if i > 0 {
                    spans.push(Span::raw(" "));
                }
                let style = if word.starts_with('+') {
                    Style::default().fg(Color::Green)
                } else if word.starts_with('−') {
                    Style::default().fg(Color::Red)
                } else {
                    Style::default()
                };
                spans.push(Span::styled(word.to_owned(), style));
            }
            frame.render_widget(Line::from(spans), rect);
            if let Some(i) = row.file {
                let path = entries[i].path.clone();
                if let Some(map) = hits.as_deref_mut() {
                    map.add(
                        rect,
                        mouse::Target::WorkingChange(self.root().to_owned(), path),
                    );
                } else {
                    crate::modal::control(rect, crate::modal::Control::ChangedFile(path));
                }
            }
        }
        let track = crate::scrollbar::border_track(area, body);
        if let Some(map) = hits {
            map.bar(
                frame,
                mouse::ListViewport::new(body, track, mouse::Surface::WorkingChanges),
                rows.len(),
                page,
                top,
            );
        } else {
            crate::scrollbar::draw(frame, track, rows.len(), page, top);
        }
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

fn full_path(file: &File) -> String {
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
    label
}

fn extent_label(file: &File) -> String {
    match file.extent {
        Extent::Lines(added, deleted) => format!("+{added} −{deleted}"),
        Extent::Binary => "Binary".into(),
        Extent::Repository => "Git repository".into(),
        Extent::Unavailable => "Extent unavailable".into(),
    }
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

fn clean(path: &Path) -> String {
    crate::browser::safe_text(&path.to_string_lossy())
}
fn state_label(file: &File) -> String {
    file.patches
        .iter()
        .map(|p| group_name(p.group))
        .collect::<Vec<_>>()
        .join(", ")
}
fn compact(text: &str, width: usize) -> String {
    let suffix = Path::new(text)
        .extension()
        .and_then(|e| e.to_str())
        .map_or(0, |e| e.width() + 1);
    compact_middle(text, width, suffix)
}

fn compact_middle(text: &str, width: usize, suffix: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    if text.width() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let budget = width - 1;
    let left_budget = (budget / 2).min(budget.saturating_sub(suffix.min(budget)));
    let mut left = String::new();
    for g in text.graphemes(true) {
        if left.width() + g.width() > left_budget {
            break;
        }
        left.push_str(g);
    }
    let mut end = text.len();
    let mut used = left.width();
    for (idx, g) in text.grapheme_indices(true).rev() {
        if used + g.width() > budget {
            break;
        }
        used += g.width();
        end = idx;
    }
    format!("{left}…{}", &text[end..])
}

#[derive(Default)]
struct TreeRow {
    file: Option<usize>,
    guide: String,
    title: String,
    changes: String,
}
#[derive(Default)]
struct Directory {
    children: BTreeMap<PathBuf, Directory>,
    files: Vec<usize>,
    count: usize,
    add: u64,
    del: u64,
    binary: usize,
    other: usize,
}
fn tree(files: &[File]) -> Vec<TreeRow> {
    let mut root = Directory::default();
    for (i, file) in files.iter().enumerate() {
        let mut dir = &mut root;
        for component in file.path.parent().into_iter().flat_map(Path::components) {
            dir = dir
                .children
                .entry(PathBuf::from(component.as_os_str()))
                .or_default();
            dir.count += 1;
            match file.extent {
                Extent::Lines(a, d) => {
                    dir.add += a;
                    dir.del += d
                }
                Extent::Binary => dir.binary += 1,
                _ => dir.other += 1,
            }
        }
        dir.files.push(i);
    }
    let mut rows = Vec::new();
    root.emit(files, 0, &mut rows);
    rows
}
impl Directory {
    fn emit(&self, files: &[File], depth: usize, rows: &mut Vec<TreeRow>) {
        for (path, child) in &self.children {
            if depth == 0 && !rows.is_empty() {
                rows.push(TreeRow::default());
            }
            let mut child = child;
            let mut path = path.clone();
            while child.files.is_empty() && child.children.len() == 1 {
                let (next, dir) = child.children.first_key_value().unwrap();
                path.push(next);
                child = dir;
            }
            let mut changes = format!("+{} −{}", child.add, child.del);
            if child.binary > 0 {
                changes += &format!(" · {} binary", child.binary);
            }
            if child.other > 0 {
                changes += &format!(" · {} other", child.other);
            }
            rows.push(TreeRow {
                file: None,
                guide: "  ".repeat(depth),
                title: format!(
                    "{}/ · {} {}",
                    clean(&path),
                    child.count,
                    if child.count == 1 { "file" } else { "files" }
                ),
                changes,
            });
            child.emit(files, depth + 1, rows);
        }
        if depth == 0 && !rows.is_empty() && !self.files.is_empty() {
            rows.push(TreeRow::default());
        }
        for (n, &i) in self.files.iter().enumerate() {
            let file = &files[i];
            let guide = if depth == 0 {
                String::new()
            } else {
                format!(
                    "{}{}",
                    "  ".repeat(depth - 1),
                    if n + 1 == self.files.len() {
                        "└─ "
                    } else {
                        "├─ "
                    }
                )
            };
            rows.push(TreeRow {
                file: Some(i),
                guide,
                title: clean(Path::new(file.path.file_name().unwrap_or_default())),
                changes: extent_label(file),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[tokio::test]
    async fn directory_totals_and_file_colors_follow_real_git_changes() {
        let checkout = tempfile::tempdir().unwrap();
        let root = checkout.path();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .current_dir(root)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            )
        };
        git(&["init", "-q"]);
        let dir = root.join("src/deep");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("lib.rs");
        std::fs::write(&file, "before\n").unwrap();
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-qm",
            "base",
        ]);
        std::fs::write(&file, "staged\n").unwrap();
        git(&["add", "."]);
        std::fs::write(&file, "after\nmore\n").unwrap();
        std::fs::write(dir.join("image.bin"), [0, 1]).unwrap();
        let files = working_changes::read(root).await.unwrap();
        let rows = tree(&files);
        assert_eq!(rows[0].title, "src/deep/ · 2 files");
        assert_eq!(rows[0].changes, "+2 −1 · 1 binary");
        let order = rows.iter().filter_map(|r| r.file).collect();
        let pane = Pane {
            files: Files {
                root: root.to_owned(),
                revision: 0,
                result: Some(Ok(files)),
                task: None,
                rows,
                order,
            },
            selected: Some("src/deep/lib.rs".into()),
            diff: None,
            top: Cell::new(0),
            page: Cell::new(1),
            follow_selection: Cell::new(true),
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        terminal
            .draw(|frame| pane.draw_tree(frame, frame.area(), true, None))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let color = |row: u16, text: &str| {
            let line: String = (0..100).map(|x| buffer[(x, row)].symbol()).collect();
            let x = line[..line.find(text).unwrap()].width() as u16;
            buffer[(x, row)].fg
        };
        assert_eq!(color(2, "Untracked"), Color::Magenta);
        assert_eq!(color(3, "Staged"), Color::Cyan);
        assert_eq!(color(3, "Unstaged"), Color::Yellow);
        assert_eq!(color(3, "+2"), Color::Green);
        assert_eq!(color(3, "−1"), Color::Red);
    }
}
