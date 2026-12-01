use super::{Browser, KeyCode, KeyEvent, KeyEventKind, mouse};
use crate::error_dialog::ErrorDialog;
use crate::working_changes::{self, Entry, Group};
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileKey {
    group: Group,
    path: PathBuf,
}

impl From<&Entry> for FileKey {
    fn from(entry: &Entry) -> Self {
        Self {
            group: entry.group,
            path: entry.path.clone(),
        }
    }
}

struct Diff {
    task: Option<JoinHandle<Result<String, String>>>,
    result: Option<Result<String, String>>,
    scroll: u16,
    limit: Cell<u16>,
}

impl Diff {
    fn request(root: &Path, entry: Entry, scroll: u16) -> Self {
        let root = root.to_owned();
        Self {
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
    task: Option<JoinHandle<Result<Vec<Entry>, String>>>,
    result: Option<Result<Vec<Entry>, String>>,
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

    fn entries(&self) -> Result<&[Entry], &str> {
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
                for (entry, heading) in grouped(entries) {
                    if let Some(heading) = heading {
                        body.push_str("\n\n");
                        body.push_str(heading);
                    }
                    body.push_str("\n  ");
                    body.push_str(&crate::browser::safe_text(&entry.path.to_string_lossy()));
                }
            }
            Err(status) => {
                body.push_str("\n\n");
                body.push_str(status);
            }
        }
        body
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
            let selected = self.selected_entry().cloned();
            if selected.is_none() {
                self.selected = self.entries().first().map(FileKey::from);
                self.follow_selection.set(true);
            }
            if let Some(diff) = self.diff.take() {
                self.diff = selected.map(|entry| Diff::request(self.root(), entry, diff.scroll));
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

    fn entries(&self) -> &[Entry] {
        self.files.entries().unwrap_or_default()
    }

    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.entries()
            .iter()
            .position(|entry| selected.group == entry.group && selected.path == entry.path)
    }

    fn selected_entry(&self) -> Option<&Entry> {
        self.entries().get(self.selected_index()?)
    }

    pub(super) fn open(&mut self, file: FileKey) -> bool {
        if self.diff.is_some() {
            return false;
        }
        let Some(entry) = self
            .entries()
            .iter()
            .find(|entry| file.group == entry.group && file.path == entry.path)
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
        self.selected = self.entries().get(next).map(FileKey::from);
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
            let label = self
                .selected
                .as_ref()
                .map(|key| file_label(key.group, &key.path))
                .unwrap_or_default();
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
        let mut rows = Vec::new();
        let mut selected_row = None;
        for (index, (entry, heading)) in grouped(entries).enumerate() {
            if let Some(heading) = heading {
                rows.push((None, heading.into()));
            }
            if selected == Some(index) {
                selected_row = Some(rows.len());
            }
            let label = crate::browser::safe_text(&entry.path.to_string_lossy());
            rows.push((Some(entry), label));
        }
        let max = rows.len().saturating_sub(page);
        let mut top = self.top.get().min(max);
        if self.follow_selection.get()
            && let Some(i) = selected_row
        {
            top = top.min(i).max((i + 1).saturating_sub(page));
        }
        self.top.set(top);
        let body = crate::scrollbar::content_area(area, rows.len());
        for (i, (entry, label)) in rows.iter().enumerate().skip(top).take(page) {
            let rect = Rect::new(body.x, body.y + (i - top) as u16, body.width, 1);
            let (prefix, style) = if entry.is_none() {
                ("", Style::default().add_modifier(Modifier::BOLD))
            } else if selected_row == Some(i) {
                let style = if focused {
                    Style::default().fg(Color::Black).bg(Color::Cyan)
                } else {
                    Style::default().add_modifier(Modifier::BOLD)
                };
                ("> ", style)
            } else {
                ("  ", Style::default())
            };
            frame.render_widget(
                Paragraph::new(format!("{prefix}{label}")).style(style),
                rect,
            );
            if let Some(entry) = entry {
                hits.add(
                    rect,
                    mouse::Target::WorkingChange(self.root().to_owned(), FileKey::from(*entry)),
                );
            }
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

fn grouped(entries: &[Entry]) -> impl Iterator<Item = (&Entry, Option<&'static str>)> {
    entries.iter().scan(None, |group, entry| {
        let heading =
            (group.replace(entry.group) != Some(entry.group)).then(|| group_name(entry.group));
        Some((entry, heading))
    })
}

fn group_name(group: Group) -> &'static str {
    match group {
        Group::Staged => "Staged",
        Group::Unstaged => "Unstaged",
        Group::Untracked => "Untracked",
    }
}

fn file_label(group: Group, path: &Path) -> String {
    format!(
        "{} · {}",
        group_name(group),
        crate::browser::safe_text(&path.to_string_lossy())
    )
}
