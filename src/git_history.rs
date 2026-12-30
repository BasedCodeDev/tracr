//! Demand-driven replacement of complete Git graph prefixes.
use crate::git::{CommitRecord, GraphRow};
use crate::git_discovery::BackendFuture;
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{cell::Cell, path::PathBuf, sync::Arc};
use tokio::task::JoinHandle;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub trait Backend: Send + Sync {
    fn mainline(
        &self,
        _path: PathBuf,
    ) -> BackendFuture<Result<Option<crate::git::Mainline>, String>> {
        Box::pin(async { Ok(None) })
    }
    fn references(&self, _path: PathBuf) -> BackendFuture<Result<crate::git::References, String>> {
        Box::pin(async { Ok(crate::git::References::new()) })
    }

    fn head(&self, path: PathBuf) -> BackendFuture<Result<crate::git::Head, String>> {
        Box::pin(async move { crate::git::head(&path).await })
    }
    fn history_at(
        &self,
        path: PathBuf,
        limit: usize,
        _head: Option<String>,
    ) -> BackendFuture<Result<Vec<CommitRecord>, String>> {
        self.history(path, limit)
    }

    fn history(
        &self,
        path: PathBuf,
        limit: usize,
    ) -> BackendFuture<Result<Vec<CommitRecord>, String>>;
}
struct Native;
impl Backend for Native {
    fn mainline(
        &self,
        path: PathBuf,
    ) -> BackendFuture<Result<Option<crate::git::Mainline>, String>> {
        Box::pin(async move { crate::git::mainline(&path).await })
    }
    fn references(&self, path: PathBuf) -> BackendFuture<Result<crate::git::References, String>> {
        Box::pin(async move { crate::git::history_references(&path).await })
    }

    fn history_at(
        &self,
        path: PathBuf,
        limit: usize,
        head: Option<String>,
    ) -> BackendFuture<Result<Vec<CommitRecord>, String>> {
        Box::pin(async move { crate::git::history_at(&path, limit, head.as_deref()).await })
    }

    fn history(
        &self,
        path: PathBuf,
        limit: usize,
    ) -> BackendFuture<Result<Vec<CommitRecord>, String>> {
        Box::pin(async move { crate::git::history(&path, limit).await })
    }
}
pub enum Movement {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
}
type ReadResult = (
    Result<Vec<CommitRecord>, String>,
    Option<Result<(crate::git::References, Option<Arc<crate::git::Mainline>>), String>>,
);
type ReadTask = (u64, usize, JoinHandle<ReadResult>);

struct Snapshot {
    mainline: Option<Arc<crate::git::Mainline>>,
    rows: Vec<GraphRow>,
    tails: std::collections::BTreeMap<usize, std::ops::Range<usize>>,
    positions: std::collections::HashMap<String, usize>,
    selectable: Vec<usize>,
    width: usize,
}
#[cfg(test)]
fn construct(records: Vec<CommitRecord>, cancel: &AtomicBool) -> Result<Option<Snapshot>, String> {
    construct_mainline(records, None, cancel)
}
fn construct_mainline(
    records: Vec<CommitRecord>,
    mainline: Option<Arc<crate::git::Mainline>>,
    cancel: &AtomicBool,
) -> Result<Option<Snapshot>, String> {
    let cancelled = || cancel.load(Ordering::Relaxed);
    let mut builder = crate::git_layout::Builder::with_mainline(
        mainline
            .as_ref()
            .map(|m| m.ancestry.clone())
            .unwrap_or_default(),
    );
    for record in &records {
        if cancelled() {
            return Ok(None);
        }
        builder
            .append_cancellable(
                &crate::git_layout::Commit {
                    oid: record.oid.clone(),
                    parents: record.parents.clone(),
                },
                &cancelled,
            )
            .map_err(|error| format!("Graph layout failed: {error:?}"))?;
    }
    let layout = builder.into_layout();
    let Some(graph) = crate::git_render::render_cancellable(&layout, cancelled) else {
        return Ok(None);
    };
    drop(layout);
    let width = graph.width;
    let tails = graph.commit_tail_ranges();
    let mut records = records.into_iter();
    let mut rows = Vec::with_capacity(graph.rows.len() + usize::from(graph.boundary.is_some()));
    let mut positions = std::collections::HashMap::new();
    let mut selectable = Vec::new();
    for rendered in graph.rows.into_iter().chain(graph.boundary) {
        if cancelled() {
            return Ok(None);
        }
        let record = if rendered.oid.is_some() {
            records.next()
        } else {
            None
        };
        let (oid, parents, subject, stash) = match record {
            Some(record) => {
                positions.insert(record.oid.clone(), rows.len());
                selectable.push(rows.len());
                (
                    Some(record.oid),
                    record.parents,
                    record.subject,
                    record.stash,
                )
            }
            None => (None, Vec::new(), String::new(), None),
        };
        rows.push(GraphRow {
            stash,
            graph: rendered.text(),
            graph_spans: rendered.spans,
            oid,
            parents,
            subject,
        });
    }
    Ok(Some(Snapshot {
        mainline,
        rows,
        tails,
        positions,
        selectable,
        width,
    }))
}
struct BuildTask {
    token: u64,
    limit: usize,
    cancel: Arc<AtomicBool>,
    handle: JoinHandle<Result<Option<Snapshot>, String>>,
}
impl Drop for BuildTask {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub struct History {
    mainline: Option<Arc<crate::git::Mainline>>,
    pub(crate) tails: std::collections::BTreeMap<usize, std::ops::Range<usize>>,
    revision: u64,
    pub(crate) reference_revision: u64,
    build: Option<BuildTask>,
    #[cfg(test)]
    builds_started: usize,
    positions: std::collections::HashMap<String, usize>,
    selectable: Vec<usize>,
    graph_width: usize,
    backend: Arc<dyn Backend>,
    checkout: Option<PathBuf>,
    pub head: Option<crate::git::Head>,
    pub following: bool,
    head_row: Option<usize>,
    resolve_head: bool,
    restart: bool,
    cancel_seek: bool,
    head_task: Option<JoinHandle<Result<crate::git::Head, String>>>,
    pub rows: Vec<GraphRow>,
    references: crate::git::References,
    checkout_branches: std::collections::BTreeMap<String, Option<crate::git::BranchStatus>>,
    dirty_branches: std::collections::BTreeSet<String>,
    pub reference_error: Option<String>,
    pub horizontal: Cell<usize>,
    max_width: Cell<Option<usize>>,
    pub selected: usize,
    pub top: Cell<usize>,
    pub page: Cell<usize>,
    pub error: Option<String>,
    pub exhausted: bool,
    pub limit: usize,
    path: Option<PathBuf>,
    generation: u64,
    token: u64,
    task: Option<ReadTask>,
    active: bool,
    refresh: bool,
    extend: bool,
    viewport_end: Option<usize>,
    loaded: bool,
}
impl Default for History {
    fn default() -> Self {
        Self::with_backend(Arc::new(Native))
    }
}
impl History {
    pub fn with_backend(backend: Arc<dyn Backend>) -> Self {
        Self {
            mainline: None,
            build: None,
            #[cfg(test)]
            builds_started: 0,
            positions: Default::default(),
            selectable: Vec::new(),
            graph_width: 0,
            backend,
            checkout: None,
            head: None,
            following: false,
            head_row: None,
            resolve_head: false,
            restart: false,
            cancel_seek: false,
            head_task: None,
            rows: vec![],
            revision: 0,
            reference_revision: 0,
            tails: Default::default(),
            references: crate::git::References::new(),
            checkout_branches: Default::default(),
            dirty_branches: Default::default(),
            reference_error: None,
            horizontal: Cell::new(0),
            max_width: Cell::new(None),
            selected: 0,
            top: Cell::new(0),
            page: Cell::new(1),
            error: None,
            exhausted: false,
            limit: 0,
            path: None,
            generation: 0,
            token: 0,
            task: None,
            active: false,
            refresh: false,
            extend: false,
            viewport_end: None,
            loaded: false,
        }
    }
    pub async fn checkout(&mut self, checkout: Option<PathBuf>, root_selected: bool) {
        if checkout != self.checkout {
            self.shutdown().await;
            self.checkout = checkout;
            self.horizontal.set(0);
            self.head = None;
            self.head_row = None;
            self.max_width.set(None);
            self.following = self.checkout.is_some();
            self.resolve_head = self.checkout.is_some();
            self.refresh = true;
            self.error = None;
        } else if root_selected {
            self.follow();
        }
    }
    /// Refresh metadata without rearming follow mode or resetting the viewport.
    pub fn request_refresh(&mut self) {
        self.restart = true;
        self.resolve_head = self.checkout.is_some();
        self.refresh = true;
        self.error = None;
    }
    pub fn follow(&mut self) {
        self.horizontal.set(0);
        if self.checkout.is_some() {
            self.following = true;
            self.resolve_head = true;
            self.refresh = true;
            self.restart = true;
            self.error = None;
        }
    }
    pub fn is_head(&self, row: &GraphRow) -> bool {
        row.oid.is_some()
            && row.oid.as_ref() == self.head.as_ref().and_then(|head| head.oid.as_ref())
    }
    fn viewport_wants_more(&self) -> bool {
        self.viewport_end == Some(self.limit) && !self.exhausted && self.error.is_none()
    }
    pub fn needs_poll(&self) -> bool {
        (self.active && !self.loading() && self.viewport_wants_more())
            || self
                .build
                .as_ref()
                .is_some_and(|task| task.handle.is_finished())
            || self
                .head_task
                .as_ref()
                .is_some_and(|task| task.is_finished())
            || self
                .task
                .as_ref()
                .is_some_and(|(_, _, task)| task.is_finished())
    }
    fn seeking(&self) -> bool {
        self.following
            && self
                .head
                .as_ref()
                .and_then(|head| head.oid.as_ref())
                .is_some()
            && self.head_row.is_none()
    }
    pub fn scroll_horizontal(&mut self, right: bool) {
        if self.following {
            self.cancel_seek = self.head_task.is_some() || self.seeking();
            self.following = false;
        }
        self.horizontal.set(if right {
            self.horizontal.get().saturating_add(4)
        } else {
            self.horizontal.get().saturating_sub(4)
        });
    }
    pub(crate) fn set_references(&mut self, references: crate::git::References) {
        if self.references != references {
            self.references = references;
            self.reference_revision = self.reference_revision.wrapping_add(1);
        }
    }
    /// Synchronize decoration from the displayed repository's discovery snapshot.
    pub(crate) fn set_worktrees(
        &mut self,
        repository: Option<&crate::git::Repository>,
        browser: &crate::browser::Browser,
    ) {
        let branches = repository
            .into_iter()
            .flat_map(|repo| {
                repo.worktrees
                    .iter()
                    .enumerate()
                    .filter_map(|(index, tree)| {
                        if tree.bare || tree.prunable {
                            return None;
                        }
                        let status = browser.checkout_branch_status(repo, tree);
                        let name = tree.branch.as_deref()?.strip_prefix("refs/heads/")?;
                        // A linked checkout keeps its diamond until classification is available.
                        (index > 0 || status.is_some()).then(|| (name.to_owned(), status.cloned()))
                    })
            })
            .collect();
        if self.checkout_branches != branches {
            self.checkout_branches = branches;
            self.reference_revision = self.reference_revision.wrapping_add(1);
        }
    }

    pub(crate) fn set_status(
        &mut self,
        repository: Option<&crate::git::Repository>,
        statuses: &std::collections::BTreeMap<PathBuf, crate::worktree_status::Status>,
    ) {
        let branches = repository
            .into_iter()
            .flat_map(|r| &r.worktrees)
            .filter(|w| {
                statuses
                    .get(&w.path)
                    .is_some_and(|s| s.as_ref().is_ok_and(|s| s.dirty()))
            })
            .filter_map(|w| w.branch.clone())
            .collect();
        if self.dirty_branches != branches {
            self.dirty_branches = branches;
            self.reference_revision = self.reference_revision.wrapping_add(1);
        }
    }
    fn is_dirty(&self, label: &crate::git::RefLabel) -> bool {
        label.kind == crate::git::RefKind::Local
            && self
                .dirty_branches
                .contains(&format!("refs/heads/{}", label.name))
    }

    pub(crate) fn row_background(&self, row: &GraphRow) -> Option<ratatui::style::Color> {
        let oid = row.oid.as_ref()?;
        let main = self.mainline.as_ref()?;
        if oid == &main.tip {
            Some(crate::git_render::MAINLINE_BACKGROUND)
        } else if row.parents.len() > 1 && main.ancestry.contains(oid) {
            Some(crate::git_render::MAINLINE_MERGE_BACKGROUND)
        } else {
            None
        }
    }

    fn graph_spans(&self, row: &GraphRow) -> Vec<Span<'static>> {
        let mut spans = Vec::new();
        for span in &row.graph_spans {
            let color = match span.color {
                Some(31) => Color::Red,
                Some(32) => Color::Green,
                Some(33) => Color::Yellow,
                Some(34) => Color::Blue,
                Some(35) => Color::Magenta,
                Some(36) => Color::Cyan,
                _ => Color::Reset,
            };
            if row.stash.is_some() && span.text.contains('●') {
                for ch in span.text.chars() {
                    spans.push(Span::styled(
                        if ch == '●' {
                            "▣".into()
                        } else {
                            ch.to_string()
                        },
                        Style::default().fg(if ch == '●' {
                            crate::git_render::STASH_COLOR
                        } else {
                            color
                        }),
                    ));
                }
            } else {
                spans.push(Span::styled(span.text.clone(), Style::default().fg(color)));
            }
        }
        let background = self
            .row_background(row)
            .unwrap_or(crate::git_render::GRAPH_BACKGROUND);
        for span in &mut spans {
            span.style = span.style.bg(background);
        }
        spans.push(Span::styled(
            " ".repeat(self.graph_width.saturating_sub(row.graph.width())),
            Style::default().bg(background),
        ));
        spans.push(Span::raw("  "));
        spans
    }

    pub fn row_spans(&self, row: &GraphRow) -> Vec<Span<'static>> {
        let mut spans = self.graph_spans(row);
        if row.oid.is_some() {
            if let Some(stash) = &row.stash {
                spans.push(Span::styled(
                    format!("[{}] ", stash.selectors.join(", ")),
                    Style::default().fg(crate::git_render::STASH_COLOR),
                ));
            }
            if self.is_head(row) {
                spans.push(Span::styled(
                    "[HEAD] ",
                    Style::default()
                        .fg(Color::Magenta)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            spans.push(Span::styled(
                row.subject.clone(),
                Style::default().fg(Color::Rgb(192, 192, 192)),
            ));
        }
        spans
    }

    pub(crate) fn reference_label(
        &self,
        label: &crate::git::RefLabel,
        activity: Option<Color>,
    ) -> Line<'static> {
        let mut spans = Vec::new();
        let (prefix, color) = match label.kind {
            crate::git::RefKind::Local | crate::git::RefKind::SymbolicLocal => {
                ("", crate::git_render::BRANCH_COLOR)
            }
            crate::git::RefKind::Remote | crate::git::RefKind::SymbolicRemote => {
                ("remote: ", Color::Cyan)
            }
            crate::git::RefKind::Tag => ("tag: ", Color::Yellow),
        };
        let main_label = self.mainline.as_ref().is_some_and(|main| {
            let prefix = match label.kind {
                crate::git::RefKind::Local => "refs/heads/",
                crate::git::RefKind::Remote => "refs/remotes/",
                _ => return false,
            };
            main.reference.strip_prefix(prefix) == Some(label.name.as_str())
        });
        let style =
            Style::default().fg(activity.unwrap_or(if main_label { Color::Cyan } else { color }));
        let checkout = (label.kind == crate::git::RefKind::Local)
            .then(|| self.checkout_branches.get(&label.name))
            .flatten();
        let dirty = self.is_dirty(label);
        let name = crate::browser::safe_text(&label.name);
        if checkout.is_none() && !dirty {
            spans.push(Span::styled(format!("[{prefix}{name}]"), style));
        } else {
            spans.push(Span::styled(format!("[{prefix}"), style));
            if let Some(status) = checkout {
                spans.push(match status {
                    Some(status) => crate::git_render::branch_glyph(status, |symbol| {
                        Span::styled(
                            symbol,
                            Style::default().fg(crate::activity_animation::LAVENDER),
                        )
                    }),
                    None => {
                        Span::styled("◇", Style::default().fg(crate::git_render::WORKTREE_COLOR))
                    }
                });
                spans.push(Span::styled(" ", style));
            }
            spans.push(Span::styled(name, style));
            if dirty {
                spans.push(Span::styled(" ", style));
                spans.push(Span::styled(
                    "*",
                    Style::default().fg(crate::git_render::DIRTY_COLOR),
                ));
            }
            spans.push(Span::styled("]", style));
        }
        Line::from(spans)
    }

    /// Find the nearest local branch tip at or above this graph row. History is
    /// topologically ordered, so a loaded ancestor's descendants precede it.
    pub(crate) fn previous_open_branch(&self, last: usize) -> Option<&str> {
        let main = self.mainline.as_ref()?;
        let default_branch = main.reference.strip_prefix("refs/heads/");
        let mut merged = std::collections::HashSet::new();
        let mut nearest = None;
        for row in self.rows.get(..=last)? {
            let Some(oid) = row.oid.as_deref().filter(|_| row.stash.is_none()) else {
                continue;
            };
            let first_parent = main.ancestry.contains(oid);
            let side_history = merged.remove(oid);
            if first_parent || side_history {
                merged.extend(row.parents.iter().map(String::as_str));
            }
            // As with checkout classification, a branch on the first-parent
            // line can be freshly created or fast-forwarded and counts as open.
            if (first_parent || !side_history)
                && self.references.get(oid).is_some_and(|labels| {
                    labels.iter().any(|label| {
                        label.kind == crate::git::RefKind::Local
                            && Some(label.name.as_str()) != default_branch
                    })
                })
            {
                nearest = Some(oid);
            }
        }
        nearest
    }

    pub(crate) fn reference_labels(&self, oid: &str) -> Vec<&crate::git::RefLabel> {
        let mut labels: Vec<_> = self.references.get(oid).into_iter().flatten().collect();
        labels.sort_by_key(|label| label.branch_display_order());
        labels
    }

    pub(crate) fn wrap_reference_labels(
        &self,
        width: usize,
        labels: impl IntoIterator<Item = Line<'static>>,
    ) -> Vec<Line<'static>> {
        // Leave room to display wide graphemes when the graph itself needs horizontal scrolling.
        let capacity = width.saturating_sub(self.graph_width + 2).max(2);
        let mut lines = Vec::new();
        let mut line = Line::default();
        let mut used = 0;
        for label in labels {
            let width = label.width();
            if used > 0 && used + 1 + width > capacity {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            if used > 0 {
                line.spans.push(Span::raw(" "));
                used += 1;
            }
            if width <= capacity {
                line.spans.extend(label.spans);
                used += width;
                continue;
            }
            for span in label.spans {
                let mut chunk = String::new();
                for grapheme in span.content.graphemes(true) {
                    let width = grapheme.width();
                    if used > 0 && used + width > capacity {
                        if !chunk.is_empty() {
                            line.spans
                                .push(Span::styled(std::mem::take(&mut chunk), span.style));
                        }
                        lines.push(std::mem::take(&mut line));
                        used = 0;
                    }
                    chunk.push_str(grapheme);
                    used += width;
                }
                if !chunk.is_empty() {
                    line.spans.push(Span::styled(chunk, span.style));
                }
            }
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        if !line.spans.is_empty() {
            lines.push(line);
        }
        lines
    }

    #[cfg(test)]
    fn reference_lines(&self, oid: &str, width: usize) -> Vec<Line<'static>> {
        self.wrap_reference_labels(
            width,
            self.reference_labels(oid)
                .into_iter()
                .map(|label| self.reference_label(label, None)),
        )
    }

    pub(crate) fn reference_line_width(&self, line: &Line<'_>) -> usize {
        self.graph_width + 2 + line.width()
    }

    pub fn clamp_horizontal(&self, width: usize) {
        let max = self
            .max_width
            .get()
            .unwrap_or_else(|| {
                let max = self
                    .rows
                    .iter()
                    .map(|row| {
                        let mut width = self.graph_width + 2;
                        if row.oid.is_some() {
                            width += row.subject.width() + if self.is_head(row) { 7 } else { 0 };
                            if let Some(stash) = &row.stash {
                                width += stash.selectors.join(", ").width() + 3;
                            }
                        }
                        width
                    })
                    .max()
                    .unwrap_or(0);
                self.max_width.set(Some(max));
                max
            })
            .saturating_sub(width);
        self.horizontal.set(self.horizontal.get().min(max));
    }
    pub fn repository(&self) -> Option<PathBuf> {
        self.path.clone()
    }
    pub fn present(&self) -> bool {
        self.path.is_some()
    }
    pub fn loading(&self) -> bool {
        self.task.is_some() || self.build.is_some() || self.head_task.is_some()
    }
    /// A navigation target is settled only after HEAD, history and graph installation.
    pub(crate) fn navigation_ready(&self) -> bool {
        self.error.is_some()
            || (self.loaded
                && !self.restart
                && !self.refresh
                && !self.resolve_head
                && !self.loading()
                && (!self.seeking() || self.exhausted))
    }
    pub fn notice(&self) -> Option<String> {
        if let Some(error) = &self.error {
            return Some(format!(
                "Git: {error} · r retry (previous data may be stale)"
            ));
        }
        let status = if self.reference_error.is_some() {
            "references unavailable/stale · r retry"
        } else if self.head.as_ref().is_some_and(|head| head.oid.is_none()) {
            "no commits yet"
        } else if self.following
            && (self.resolve_head || self.head_task.is_some() || self.seeking())
        {
            "locating HEAD…"
        } else if self.loading() && !self.loaded {
            "loading…"
        } else if self.loading() {
            "loading more…"
        } else if self.loaded && self.rows.is_empty() {
            "empty"
        } else {
            return None;
        };
        Some(format!("Git: {status}"))
    }
    pub fn visible_range(&self, height: usize) -> std::ops::Range<usize> {
        self.page.set(height.max(1));
        let mut top = self.top.get().min(self.rows.len().saturating_sub(height));
        if self.selected < top {
            top = self.selected;
        }
        if self.selected >= top + height.max(1) {
            top = self.selected + 1 - height.max(1);
        }
        self.top.set(top);
        top..(top + height).min(self.rows.len())
    }
    /// Scroll affordances derived only from the cached, clamped viewport.
    pub fn scroll_availability(&self, visible: &std::ops::Range<usize>) -> (bool, bool) {
        if !self.loaded || self.selectable.is_empty() || visible.is_empty() {
            return (false, false);
        }
        let above = self.selectable[0] < visible.start;
        let below = self
            .selectable
            .last()
            .is_some_and(|index| *index >= visible.end)
            || !self.exhausted;
        (above, below)
    }

    pub fn navigate(&mut self, movement: Movement) {
        if self.following {
            self.cancel_seek = self.head_task.is_some() || self.seeking();
            self.following = false;
        }
        let commits = &self.selectable;
        if commits.is_empty() {
            return;
        }
        let target = match movement {
            Movement::Up => commits
                .partition_point(|i| *i < self.selected)
                .checked_sub(1)
                .map(|i| commits[i]),
            Movement::Down => commits
                .get(commits.partition_point(|i| *i <= self.selected))
                .copied(),
            Movement::PageUp => Some(
                commits[commits
                    .partition_point(|i| *i <= self.selected.saturating_sub(self.page.get()))
                    .saturating_sub(1)],
            ),
            Movement::PageDown => Some(
                commits[commits
                    .partition_point(|i| *i < self.selected.saturating_add(self.page.get()))
                    .min(commits.len() - 1)],
            ),
            Movement::Home => commits.first().copied(),
            Movement::End => commits.last().copied(),
        };
        if let Some(target) = target {
            self.selected = target;
        }
        // Only a navigation event arms expansion; completion cannot arm another.
        self.extend = self.error.is_none()
            && !self.exhausted
            && commits.len() - commits.partition_point(|i| *i <= self.selected) < self.page.get();
    }
    /// Request one more history page when a detached viewport reaches the
    /// loaded boundary. Repeated wheel reports for that page coalesce.
    pub(crate) fn scroll_to_boundary(&mut self, at_end: bool) {
        self.viewport_end = (at_end && self.loaded && !self.exhausted && self.error.is_none())
            .then_some(self.limit);
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Select a commit anchor while a presentation row may represent a session.
    pub fn select_row(&mut self, index: usize) {
        if self.following {
            self.cancel_seek = self.head_task.is_some() || self.seeking();
            self.following = false;
        }
        self.selected = index;
        self.extend = self.error.is_none()
            && !self.exhausted
            && self.selectable.len() - self.selectable.partition_point(|i| *i <= index)
                < self.page.get();
    }

    pub(crate) fn continuation_spans(&self, anchor: usize) -> Vec<Span<'static>> {
        let spans = crate::git_render::annotation_continuation(&self.rows[anchor]);
        let graph: String = spans.iter().map(|s| s.text.as_str()).collect();
        let annotation = GraphRow {
            stash: None,
            graph,
            graph_spans: spans,
            oid: None,
            parents: vec![],
            subject: String::new(),
        };
        self.graph_spans(&annotation)
    }

    pub(crate) fn working_changes_spans(&self, anchor: usize, label: &str) -> Vec<Span<'static>> {
        let graph_spans = crate::git_render::working_changes_connection(&self.rows[anchor]);
        let row = GraphRow {
            graph: graph_spans.iter().map(|span| span.text.as_str()).collect(),
            graph_spans,
            oid: None,
            stash: None,
            parents: Vec::new(),
            subject: String::new(),
        };
        let mut spans = self.graph_spans(&row);
        spans.push(Span::styled(
            format!("Working changes · {label}"),
            Style::default().fg(crate::git_render::WORKING_CHANGES_COLOR),
        ));
        spans
    }

    pub fn session_spans(&self, anchor: usize, connector: Option<usize>) -> Vec<Span<'static>> {
        let mut result = match connector {
            Some(index) => self.graph_spans(&self.rows[index]),
            None => self.continuation_spans(anchor),
        };
        result.push(Span::raw("  "));
        result
    }

    pub async fn shutdown(&mut self) {
        self.token += 1;
        if let Some(task) = self.head_task.take() {
            task.abort();
            let _ = task.await;
        }
        if let Some((_, _, task)) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
        if let Some(mut build) = self.build.take() {
            build.cancel.store(true, Ordering::Relaxed);
            let _ = (&mut build.handle).await;
        }
        self.extend = false;
        self.viewport_end = None;
    }
    #[cfg(test)]
    pub(crate) fn replace_records_for_test(&mut self, records: Vec<CommitRecord>) {
        let limit = records.len() + 1;
        let snapshot = construct(records, &AtomicBool::new(false))
            .unwrap()
            .unwrap();
        self.install(snapshot, limit);
    }

    #[cfg(test)]
    fn replace(&mut self, rows: Vec<GraphRow>, limit: usize) {
        let positions = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.oid.clone().map(|id| (id, i)))
            .collect();
        let selectable = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.oid.as_ref().map(|_| i))
            .collect();
        let width = rows
            .iter()
            .map(|r| unicode_width::UnicodeWidthStr::width(r.graph.as_str()))
            .max()
            .unwrap_or(0);
        self.install(
            Snapshot {
                mainline: None,
                tails: Default::default(),
                rows,
                positions,
                selectable,
                width,
            },
            limit,
        );
    }
    fn install(&mut self, snapshot: Snapshot, limit: usize) {
        let Snapshot {
            mainline,
            rows,
            tails,
            positions,
            selectable,
            width,
        } = snapshot;
        self.mainline = mainline;
        let offset = self.selected.saturating_sub(self.top.get());
        let selected = self
            .rows
            .get(self.selected)
            .and_then(|row| row.oid.as_ref());
        let locate = |id: &String| positions.get(id.as_str()).copied();
        let preserved = selected.and_then(locate).or_else(|| {
            self.rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.oid.is_some())
                .filter_map(|(i, row)| {
                    locate(row.oid.as_ref().unwrap())
                        .map(|new| ((i.abs_diff(self.selected), i < self.selected), new))
                })
                .min_by_key(|(distance, _)| *distance)
                .map(|(_, index)| index)
        });
        self.selected = preserved
            .or_else(|| rows.iter().position(|row| row.oid.is_some()))
            .unwrap_or(0);
        self.top.set(self.selected.saturating_sub(offset));
        self.exhausted = selectable.len() < limit;
        self.positions = positions;
        self.selectable = selectable;
        self.graph_width = width;
        self.rows = rows;
        self.tails = tails;
        self.revision = self.revision.wrapping_add(1);
        self.head_row = self
            .head
            .as_ref()
            .and_then(|head| head.oid.as_ref())
            .and_then(|oid| self.positions.get(oid).copied());
        self.max_width.set(None);
        self.loaded = true;
        self.limit = limit;
        self.error = None;
        if self.following {
            if let Some(index) = self.head_row {
                self.selected = index;
            } else if self.seeking() && self.exhausted {
                self.error = Some("Selected HEAD is unavailable in history".into());
            }
        }
    }
    pub async fn tick(
        &mut self,
        path: Option<PathBuf>,
        generation: u64,
        active: bool,
        initial_page: usize,
    ) {
        if self.restart || self.cancel_seek {
            let cancel = self.cancel_seek;
            let extend = self.extend;
            self.shutdown().await;
            self.extend = extend;
            self.restart = false;
            self.cancel_seek = false;
            if cancel {
                self.refresh = false;
                self.resolve_head = false;
            }
        }
        if path != self.path || generation != self.generation {
            let extend = self.extend && path == self.path;
            self.shutdown().await;
            self.extend = extend;
            if path != self.path {
                self.following = self.checkout.is_some();
                self.rows.clear();
                self.tails.clear();
                self.positions.clear();
                self.selectable.clear();
                self.graph_width = 0;
                self.head_row = None;
                self.max_width.set(None);
                self.references.clear();
                self.mainline = None;
                self.checkout_branches.clear();
                self.dirty_branches.clear();
                self.reference_error = None;
                self.horizontal.set(0);
                self.selected = 0;
                self.top.set(0);
                self.limit = 0;
                self.loaded = false;
                self.exhausted = false;
            }
            self.path = path;
            self.generation = generation;
            self.refresh = true;
            self.resolve_head = self.checkout.is_some();
            self.error = None;
        }
        if !active {
            if self.active {
                self.shutdown().await;
            }
            self.active = false;
            return;
        }
        if !self.active {
            self.refresh = true;
            self.resolve_head = self.checkout.is_some();
        }
        self.active = true;
        if self.resolve_head {
            if let Some(checkout) = self.checkout.clone() {
                if self.head_task.is_none() {
                    self.head_task = Some(tokio::spawn(self.backend.head(checkout)));
                }
                if !self.head_task.as_ref().unwrap().is_finished() {
                    return;
                }
                let result = self
                    .head_task
                    .take()
                    .unwrap()
                    .await
                    .unwrap_or_else(|error| Err(error.to_string()));
                self.resolve_head = false;
                match result {
                    Ok(head) => {
                        self.head = Some(head);
                        self.head_row = self
                            .head
                            .as_ref()
                            .and_then(|head| head.oid.as_ref())
                            .and_then(|oid| self.positions.get(oid).copied());
                        self.max_width.set(None);
                        self.refresh = true;
                    }
                    Err(error) => {
                        self.error = Some(format!("Checkout HEAD unavailable: {error}"));
                        self.refresh = false;
                        self.extend = false;
                        return;
                    }
                }
            } else {
                self.resolve_head = false;
            }
        }
        if self
            .task
            .as_ref()
            .is_some_and(|(_, _, task)| task.is_finished())
        {
            let (token, limit, task) = self.task.take().unwrap();
            let (result, references) = task
                .await
                .unwrap_or_else(|error| (Err(error.to_string()), None));
            if token == self.token {
                let mut mainline = self.mainline.clone();
                if let Some(references) = references {
                    match references {
                        Ok((refs, resolved)) => {
                            mainline = resolved;
                            self.set_references(refs);
                            self.reference_error = None;
                        }
                        Err(error) => self.reference_error = Some(error),
                    }
                }
                match result {
                    Ok(records)
                        if self.loaded
                            && mainline == self.mainline
                            && records.len() == self.selectable.len()
                            && records.iter().zip(&self.selectable).all(|(record, index)| {
                                let row = &self.rows[*index];
                                row.oid.as_ref() == Some(&record.oid)
                                    && row.parents == record.parents
                                    && row.subject == record.subject
                                    && row.stash == record.stash
                            }) =>
                    {
                        // Ref/HEAD-only changes reuse geometry and its row map.
                        self.limit = limit;
                        self.exhausted = records.len() < limit;
                        self.error = None;
                        if self.following {
                            if let Some(index) = self.head_row {
                                self.selected = index;
                            }
                        }
                    }
                    Ok(records) => {
                        #[cfg(test)]
                        {
                            self.builds_started += 1;
                        }
                        let cancel = Arc::new(AtomicBool::new(false));
                        let signal = cancel.clone();
                        self.build = Some(BuildTask {
                            token,
                            limit,
                            cancel,
                            handle: tokio::task::spawn_blocking(move || {
                                construct_mainline(records, mainline, &signal)
                            }),
                        });
                    }
                    Err(error) => {
                        self.limit = limit;
                        self.error = Some(error);
                    }
                }
            }
        }
        if self
            .build
            .as_ref()
            .is_some_and(|build| build.handle.is_finished())
        {
            let mut build = self.build.take().unwrap();
            let result = (&mut build.handle)
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
            if build.token == self.token {
                match result {
                    Ok(Some(snapshot)) => {
                        self.install(snapshot, build.limit);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        self.error = Some(error);
                        self.limit = build.limit;
                    }
                }
            }
        }
        let seek = self.error.is_none() && self.seeking() && !self.exhausted;
        // Navigation during a refresh retains its demand, but a completed
        // expansion may already have moved the boundary beyond the selection.
        if self.extend && self.task.is_none() && self.build.is_none() {
            self.extend = self.error.is_none()
                && !self.exhausted
                && self.selectable.len() - self.selectable.partition_point(|i| *i <= self.selected)
                    < self.page.get();
        }
        if self.task.is_none()
            && self.build.is_none()
            && (self.refresh || self.extend || seek || self.viewport_wants_more())
        {
            if let Some(path) = self.path.clone() {
                let limit = if self.refresh {
                    self.limit.max(128).max(if self.loaded {
                        0
                    } else {
                        initial_page.saturating_mul(4)
                    })
                } else {
                    self.limit.saturating_mul(2)
                };
                self.token += 1;
                let refs = self.refresh.then(|| self.backend.references(path.clone()));
                let mainline = self.refresh.then(|| self.backend.mainline(path.clone()));
                let history = self.backend.history_at(
                    path,
                    limit,
                    self.head.as_ref().and_then(|head| head.oid.clone()),
                );
                self.task = Some((
                    self.token,
                    limit,
                    tokio::spawn(async move {
                        let refs = match refs {
                            Some(future) => {
                                let (refs, mainline) = tokio::join!(future, mainline.unwrap());
                                Some(refs.and_then(|refs| {
                                    mainline.map(|mainline| (refs, mainline.map(Arc::new)))
                                }))
                            }
                            None => None,
                        };
                        (history.await, refs)
                    }),
                ));
                self.error = None;
            }
            if !self.refresh {
                self.viewport_end = None;
                self.extend = false;
            }
            self.refresh = false;
        }
    }
}
impl Drop for History {
    fn drop(&mut self) {
        if let Some(task) = self.head_task.take() {
            task.abort();
        }
        if let Some((_, _, task)) = self.task.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::{mpsc, oneshot};
    type Reply = oneshot::Sender<Result<Vec<GraphRow>, String>>;
    struct Controlled(mpsc::UnboundedSender<(usize, Reply)>);
    impl Backend for Controlled {
        fn history(
            &self,
            _: PathBuf,
            limit: usize,
        ) -> BackendFuture<Result<Vec<CommitRecord>, String>> {
            let (tx, rx) = oneshot::channel();
            self.0.send((limit, tx)).unwrap();
            Box::pin(async move { rx.await.unwrap().map(input_records) })
        }
    }
    fn input_records(rows: Vec<GraphRow>) -> Vec<CommitRecord> {
        rows.into_iter()
            .filter_map(|row| {
                row.oid.map(|oid| CommitRecord {
                    stash: row.stash,
                    oid,
                    parents: row.parents,
                    subject: row.subject,
                })
            })
            .collect()
    }
    fn rows(n: usize) -> Vec<GraphRow> {
        (0..n)
            .map(|i| GraphRow {
                stash: None,
                graph: "●".into(),
                graph_spans: vec![crate::git::GraphSpan {
                    text: "●".into(),
                    color: Some(36),
                }],
                oid: Some(format!("{i:040x}")),
                parents: vec![format!("{:040x}", i + 1)],
                subject: format!("commit {i}"),
            })
            .collect()
    }
    #[test]
    fn tip_and_older_merges_have_distinct_row_highlights() {
        use crate::git_render::{GRAPH_BACKGROUND, MAINLINE_BACKGROUND, MAINLINE_MERGE_BACKGROUND};
        let mut h = History::default();
        h.replace(rows(4), 128);
        let oid = |i: usize| format!("{i:040x}");
        h.mainline = Some(Arc::new(crate::git::Mainline {
            reference: "refs/heads/main".into(),
            tip: oid(0),
            ancestry: [oid(0), oid(1), oid(2)].into_iter().collect(),
        }));
        h.rows[1].parents.push(oid(99)); // Older mainline merge.
        h.rows[3].parents.push(oid(99)); // Feature merge, outside mainline.
        let expected = [
            Some(MAINLINE_BACKGROUND),
            Some(MAINLINE_MERGE_BACKGROUND),
            None,
            None,
        ];
        for (row, background) in h.rows.iter().zip(expected) {
            assert_eq!(h.row_background(row), background);
            assert_eq!(
                h.row_spans(row)[0].style.bg,
                Some(background.unwrap_or(GRAPH_BACKGROUND))
            );
        }
        h.rows[0].parents.push(oid(99));
        assert_eq!(h.row_background(&h.rows[0]), Some(MAINLINE_BACKGROUND));
        // Following a different checkout must not transfer the tip highlight.
        h.head = Some(crate::git::Head {
            oid: Some(oid(3)),
            branch: Some("feature".into()),
        });
        assert_eq!(h.row_background(&h.rows[3]), None);
        assert_eq!(h.row_background(&h.rows[0]), Some(MAINLINE_BACKGROUND));
        h.mainline = None;
        assert!(h.rows.iter().all(|row| h.row_background(row).is_none()));
    }

    #[test]
    fn shading_aligns_commit_connector_and_session_rows() {
        use ratatui::style::Color;
        use unicode_width::UnicodeWidthStr;

        let mut h = History::default();
        h.replace(rows(2), 128);
        h.graph_width = 3;
        let connector = GraphRow {
            graph: "│ │".into(),
            graph_spans: vec![crate::git::GraphSpan {
                text: "│ │".into(),
                color: Some(36),
            }],
            oid: None,
            parents: vec![],
            subject: String::new(),
            stash: None,
        };
        h.rows.push(connector);
        let commit = h.row_spans(&h.rows[0]);
        let connector = h.row_spans(&h.rows[2]);
        let session = h.session_spans(0, None);
        let shared_session = h.session_spans(0, Some(2));
        for spans in [&commit, &connector, &session, &shared_session] {
            let shaded: Vec<_> = spans
                .iter()
                .take_while(|span| span.style.bg == Some(Color::Rgb(40, 40, 40)))
                .collect();
            assert_eq!(
                shaded.iter().map(|s| s.content.width()).sum::<usize>(),
                h.graph_width
            );
            assert!(spans[shaded.len()..].iter().all(|s| s.style.bg.is_none()));
        }
        let text = |spans: &[ratatui::text::Span<'_>]| {
            spans.iter().map(|s| s.content.as_ref()).collect::<String>()
        };
        assert_eq!(text(&commit), "●    commit 0");
        assert_eq!(text(&connector), "│ │  ");
        assert_eq!(text(&session).width(), h.graph_width + 4);
        assert_eq!(text(&shared_session), "│ │    ");
        let widest = h
            .rows
            .iter()
            .map(|r| text(&h.row_spans(r)).width())
            .max()
            .unwrap();
        for width in [1, 5, 80] {
            h.horizontal.set(usize::MAX);
            h.clamp_horizontal(width);
            assert_eq!(h.horizontal.get(), widest.saturating_sub(width));
        }
    }

    async fn tick(h: &mut History) {
        h.tick(Some("/repo".into()), 0, true, 20).await;
    }
    async fn finish(h: &mut History) {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while h.loading() {
                tokio::task::yield_now().await;
                tick(h).await;
            }
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn mainline_refresh_rebuilds_geometry_and_expansion_reuses_metadata() {
        struct MainBackend {
            main: std::sync::Mutex<Result<Option<crate::git::Mainline>, String>>,
            calls: std::sync::atomic::AtomicUsize,
            reads: Controlled,
        }
        impl Backend for MainBackend {
            fn mainline(
                &self,
                _: PathBuf,
            ) -> BackendFuture<Result<Option<crate::git::Mainline>, String>> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                let result = self.main.lock().unwrap().clone();
                Box::pin(async move { result })
            }
            fn history(
                &self,
                path: PathBuf,
                limit: usize,
            ) -> BackendFuture<Result<Vec<CommitRecord>, String>> {
                self.reads.history(path, limit)
            }
        }
        let main = |tip: usize| crate::git::Mainline {
            reference: "refs/heads/main".into(),
            tip: format!("{tip:040x}"),
            ancestry: (tip..=200).map(|i| format!("{i:040x}")).collect(),
        };
        let (tx, mut reads) = mpsc::unbounded_channel();
        let backend = Arc::new(MainBackend {
            main: std::sync::Mutex::new(Ok(Some(main(130)))),
            calls: std::sync::atomic::AtomicUsize::new(0),
            reads: Controlled(tx),
        });
        let mut h = History::with_backend(backend.clone());
        tick(&mut h).await;
        reads.recv().await.unwrap().1.send(Ok(rows(128))).unwrap();
        finish(&mut h).await;
        assert!(h.rows[0].graph.starts_with("    ●"));
        let prefix = h.rows[..h.rows.len() - 1].to_vec();
        h.navigate(Movement::End);
        tick(&mut h).await;
        reads.recv().await.unwrap().1.send(Ok(rows(200))).unwrap();
        finish(&mut h).await;
        assert_eq!(backend.calls.load(Ordering::Relaxed), 1);
        assert_eq!(prefix, h.rows[..prefix.len()]);
        assert!(
            h.rows[h.positions[&format!("{:040x}", 130)]]
                .graph
                .starts_with('●')
        );
        let selected = h.rows[h.selected].oid.clone();
        let builds = h.builds_started;
        *backend.main.lock().unwrap() = Ok(Some(main(5)));
        h.refresh = true;
        tick(&mut h).await;
        reads.recv().await.unwrap().1.send(Ok(rows(200))).unwrap();
        finish(&mut h).await;
        assert_eq!(h.builds_started, builds + 1);
        assert_eq!(h.rows[h.selected].oid, selected);
        assert_eq!(h.mainline.as_ref().unwrap().tip, format!("{:040x}", 5));
        let graph = h.rows.clone();
        *backend.main.lock().unwrap() = Err("metadata unavailable".into());
        h.refresh = true;
        tick(&mut h).await;
        reads.recv().await.unwrap().1.send(Ok(rows(200))).unwrap();
        finish(&mut h).await;
        assert_eq!(h.rows, graph);
        assert!(h.reference_error.is_some());
        *backend.main.lock().unwrap() = Ok(None);
        h.refresh = true;
        tick(&mut h).await;
        reads.recv().await.unwrap().1.send(Ok(rows(200))).unwrap();
        finish(&mut h).await;
        assert!(h.mainline.is_none());
        assert!(h.reference_error.is_none());
        assert!(h.rows[0].graph.starts_with('●'));
    }

    #[test]
    fn mainline_label_keeps_dirty_and_worktree_accents() {
        use crate::git::{RefKind, RefLabel};
        use ratatui::style::Color;
        let mut h = History::default();
        h.replace(rows(1), 128);
        h.mainline = Some(Arc::new(crate::git::Mainline {
            reference: "refs/heads/main".into(),
            tip: h.rows[0].oid.clone().unwrap(),
            ancestry: Default::default(),
        }));
        h.references.insert(
            h.rows[0].oid.clone().unwrap(),
            vec![
                RefLabel {
                    kind: RefKind::Local,
                    name: "main".into(),
                },
                RefLabel {
                    kind: RefKind::Local,
                    name: "feature".into(),
                },
            ],
        );
        h.checkout_branches
            .insert("main".into(), Some(crate::git::BranchStatus::Default));
        h.dirty_branches.insert("refs/heads/main".into());
        let spans = h
            .reference_lines(h.rows[0].oid.as_deref().unwrap(), 200)
            .remove(0)
            .spans;
        assert!(
            spans
                .iter()
                .any(|s| s.content == "main" && s.style.fg == Some(Color::Cyan))
        );
        assert!(spans.iter().any(|s| s.content == "⑃"
            && s.style.fg == Some(Color::Red)
            && s.style.add_modifier.contains(Modifier::DIM)));
        assert!(
            spans
                .iter()
                .any(|s| s.content == "*" && s.style.fg == Some(crate::git_render::DIRTY_COLOR))
        );
        assert!(spans.iter().any(
            |s| s.content == "[feature]" && s.style.fg == Some(crate::git_render::BRANCH_COLOR)
        ));
    }

    #[tokio::test]
    async fn stash_labels_refresh_without_losing_selection_and_render_distinctly() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut h = History::with_backend(Arc::new(Controlled(tx)));
        let mut input = rows(3);
        input[0].stash = Some(crate::git::Stash {
            selectors: vec!["stash@{1}".into()],
            base: input[1].oid.clone().unwrap(),
        });
        input[0].subject = "Saved 界 e\u{301}".into();
        tick(&mut h).await;
        rx.recv().await.unwrap().1.send(Ok(input.clone())).unwrap();
        finish(&mut h).await;
        let stash_oid = input[0].oid.clone();
        h.selected = h.rows.iter().position(|r| r.oid == stash_oid).unwrap();
        let row = &h.rows[h.selected];
        assert_eq!(row.parents.len(), 1);
        let spans = h.row_spans(row);
        assert!(
            spans
                .iter()
                .any(|s| s.content == "▣" && s.style.fg == Some(crate::git_render::STASH_COLOR))
        );
        assert!(
            spans.iter().any(|s| s.content == "[stash@{1}] "
                && s.style.fg == Some(crate::git_render::STASH_COLOR))
        );
        assert!(spans.iter().any(|s| s.content == "Saved 界 e\u{301}"));
        use unicode_width::UnicodeWidthStr;
        let widest = h
            .rows
            .iter()
            .map(|r| {
                h.row_spans(r)
                    .iter()
                    .map(|s| s.content.width())
                    .sum::<usize>()
            })
            .max()
            .unwrap();
        for width in [1, 12, 80] {
            h.horizontal.set(usize::MAX);
            h.clamp_horizontal(width);
            assert_eq!(h.horizontal.get(), widest.saturating_sub(width));
        }
        input[0].stash.as_mut().unwrap().selectors = vec!["stash@{0}".into()];
        h.refresh = true;
        tick(&mut h).await;
        rx.recv().await.unwrap().1.send(Ok(input)).unwrap();
        finish(&mut h).await;
        assert_eq!(h.rows[h.selected].oid, stash_oid);
        assert_eq!(
            h.rows[h.selected].stash.as_ref().unwrap().selectors,
            ["stash@{0}"]
        );
    }

    #[test]
    fn upward_merge_jump_continues_through_open_local_branch_tips() {
        use crate::{
            browser::Browser,
            git::{RefKind, RefLabel},
            git_sessions::Presentation,
        };
        let oid = |i: usize| format!("{i:040x}");
        let mut records = rows(10);
        // 0 and 1 are open tips. The default tip (2) merged 3, whose ancestor
        // (4) still has a branch name. Row 6 is a fresh branch on mainline.
        for (i, parents) in [
            (0, vec![7]),
            (1, vec![7]),
            (2, vec![6, 3]),
            (3, vec![4]),
            (4, vec![7]),
            (5, vec![7]),
            (6, vec![7]),
            (7, vec![8, 9]),
        ] {
            records[i].parents = parents.into_iter().map(oid).collect();
        }
        let mut history = History::default();
        history.replace(records, 128);
        history.mainline = Some(Arc::new(crate::git::Mainline {
            reference: "refs/heads/main".into(),
            tip: oid(2),
            ancestry: [2, 6, 7, 8].map(oid).into_iter().collect(),
        }));
        history.set_references(
            [
                (0, RefKind::Local, "one"),
                (1, RefKind::Local, "two"),
                (2, RefKind::Local, "main"),
                (4, RefKind::Local, "landed"),
                (5, RefKind::Remote, "origin/remote-only"),
                (6, RefKind::Local, "fresh"),
            ]
            .into_iter()
            .map(|(i, kind, name)| {
                (
                    oid(i),
                    vec![RefLabel {
                        kind,
                        name: name.into(),
                    }],
                )
            })
            .collect(),
        );
        assert_eq!(history.previous_open_branch(5), Some(oid(1).as_str()));
        assert_eq!(history.previous_open_branch(6), Some(oid(6).as_str()));
        history.selected = 7;
        let mut graph = Presentation::default();
        graph.sync(&Browser::new(vec![]), &history);
        for expected in [2, 1, 0, 0] {
            graph.jump_to_merge(false, &mut history);
            assert_eq!(history.selected, expected);
        }
        graph.jump_to_merge(true, &mut history);
        assert_eq!(history.selected, 2);
    }

    #[tokio::test]
    async fn merge_jump_loads_older_pages_until_a_merge_or_the_end() {
        use crate::{browser::Browser, git_sessions::Presentation};
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut history = History::with_backend(Arc::new(Controlled(tx)));
        let browser = Browser::new(vec![]);
        let mut graph = Presentation::default();
        let mut records = rows(305);
        for i in [5, 272] {
            records[i].parents.push(format!("{:040x}", i + 2));
        }
        for limit in [128, 256, 512] {
            tick(&mut history).await;
            let (requested, reply) = rx.try_recv().unwrap();
            assert_eq!(requested, limit);
            reply
                .send(Ok(records[..limit.min(records.len())].to_vec()))
                .unwrap();
            finish(&mut history).await;
            graph.sync(&browser, &history);
            if limit == 128 {
                graph.jump_to_merge(true, &mut history);
                assert_eq!(history.rows[history.selected].subject, "commit 5");
                graph.jump_to_merge(true, &mut history);
            } else {
                graph.continue_merge_jump(&mut history, true);
            }
            if limit < 512 {
                assert!(history.needs_poll());
                assert_eq!(history.rows[history.selected].subject, "commit 5");
            }
        }
        assert_eq!(history.rows[history.selected].subject, "commit 272");
        graph.jump_to_merge(true, &mut history);
        assert_eq!(history.rows[history.selected].subject, "commit 272");
        graph.jump_to_merge(false, &mut history);
        assert_eq!(history.rows[history.selected].subject, "commit 5");
    }

    #[tokio::test]
    async fn demand_doubles_preserves_selection_and_stops_at_exhaustion() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut h = History::with_backend(Arc::new(Controlled(tx)));
        tick(&mut h).await;
        let (limit, reply) = rx.recv().await.unwrap();
        assert_eq!(limit, 128);
        tick(&mut h).await;
        assert!(rx.try_recv().is_err());
        reply.send(Ok(rows(128))).unwrap();
        finish(&mut h).await;
        assert!(!h.exhausted);
        h.visible_range(10);
        h.navigate(Movement::End);
        h.visible_range(10);
        let old_top = h.top.get();
        tick(&mut h).await;
        let (limit, reply) = rx.recv().await.unwrap();
        assert_eq!(limit, 256);
        reply.send(Ok(rows(256))).unwrap();
        finish(&mut h).await;
        assert_eq!(h.selected, 127);
        assert_eq!(h.top.get(), old_top);
        for _ in 0..3 {
            tick(&mut h).await;
        }
        assert!(rx.try_recv().is_err());
        h.navigate(Movement::End);
        tick(&mut h).await;
        let (limit, reply) = rx.recv().await.unwrap();
        assert_eq!(limit, 512);
        reply.send(Ok(rows(300))).unwrap();
        finish(&mut h).await;
        assert!(h.exhausted);
        h.navigate(Movement::End);
        tick(&mut h).await;
        assert!(!h.loading());
    }
    #[tokio::test]
    async fn scrolling_to_the_loaded_boundary_requests_one_page_and_keeps_selection() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut h = History::with_backend(Arc::new(Controlled(tx)));
        tick(&mut h).await;
        rx.recv().await.unwrap().1.send(Ok(rows(128))).unwrap();
        finish(&mut h).await;
        let selected = h.selected;
        h.scroll_to_boundary(true);
        tick(&mut h).await;
        let (limit, reply) = rx.recv().await.unwrap();
        assert_eq!(limit, 256);
        h.scroll_to_boundary(true);
        reply.send(Ok(rows(256))).unwrap();
        finish(&mut h).await;
        tick(&mut h).await;
        assert_eq!(h.selected, selected);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn navigation_during_refresh_retains_expansion_without_chaining() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut h = History::with_backend(Arc::new(Controlled(tx)));
        tick(&mut h).await;
        rx.recv().await.unwrap().1.send(Ok(rows(128))).unwrap();
        finish(&mut h).await;
        h.visible_range(10);
        h.request_refresh();
        tick(&mut h).await;
        let (limit, reply) = rx.recv().await.unwrap();
        assert_eq!(limit, 128);
        h.navigate(Movement::End);
        reply.send(Ok(rows(128))).unwrap();
        let (limit, reply) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                tick(&mut h).await;
                if let Ok(request) = rx.try_recv() {
                    break request;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(limit, 256);
        // Repeated navigation at the old boundary while expansion is pending
        // must not cause another expansion after this request completes.
        h.navigate(Movement::End);
        reply.send(Ok(rows(256))).unwrap();
        finish(&mut h).await;
        assert_eq!(h.selected, 127);
        assert!(rx.try_recv().is_err());
    }
    #[tokio::test]
    async fn cancelled_head_lookup_preserves_navigation_demand() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut h = History::with_backend(Arc::new(Controlled(tx)));
        tick(&mut h).await;
        rx.recv().await.unwrap().1.send(Ok(rows(128))).unwrap();
        finish(&mut h).await;
        h.visible_range(10);
        h.following = true;
        h.resolve_head = true;
        h.head_task = Some(tokio::spawn(std::future::pending()));
        h.navigate(Movement::End);
        tick(&mut h).await;
        let (limit, reply) = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(limit, 256);
        assert!(h.head_task.is_none());
        reply.send(Ok(rows(256))).unwrap();
        finish(&mut h).await;
        assert_eq!(h.selected, 127);
        assert!(rx.try_recv().is_err());
    }
    #[tokio::test]
    async fn failure_requires_retry_and_hide_generation_and_shutdown_cancel() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut h = History::with_backend(Arc::new(Controlled(tx)));
        tick(&mut h).await;
        rx.recv().await.unwrap().1.send(Ok(rows(128))).unwrap();
        finish(&mut h).await;
        h.navigate(Movement::End);
        tick(&mut h).await;
        rx.recv()
            .await
            .unwrap()
            .1
            .send(Err("offline".into()))
            .unwrap();
        finish(&mut h).await;
        assert_eq!(h.selectable.len(), 128);
        assert!(h.error.is_some());
        h.navigate(Movement::End);
        tick(&mut h).await;
        assert!(!h.loading());
        h.tick(Some("/repo".into()), 1, true, 20).await;
        let (limit, reply) = rx.recv().await.unwrap();
        assert_eq!(limit, 256);
        h.tick(Some("/repo".into()), 1, false, 20).await;
        assert!(reply.is_closed());
        h.tick(Some("/repo".into()), 1, true, 20).await;
        let (_, reply) = rx.recv().await.unwrap();
        reply.send(Ok(rows(200))).unwrap();
        // Even a completed result must not cross a generation/repository change.
        tokio::task::yield_now().await;
        h.tick(Some("/other".into()), 2, true, 40).await;
        assert!(h.rows.is_empty());
        let (limit, reply) = rx.recv().await.unwrap();
        assert_eq!(limit, 160);
        h.shutdown().await;
        assert!(reply.is_closed());
    }
    #[test]
    fn replacement_fallback_and_navigation_skip_connectors() {
        let mut h = History::default();
        h.replace(rows(8), 8);
        h.selected = 3;
        h.top.set(2);
        let mut next = rows(8);
        next.remove(3);
        h.replace(next, 8);
        assert_eq!(h.rows[h.selected].subject, "commit 4");
        assert_eq!(h.selected - h.top.get(), 1);
        h.rows.insert(
            0,
            GraphRow {
                stash: None,
                graph: "| ".into(),
                graph_spans: vec![],
                oid: None,
                parents: Vec::new(),
                subject: String::new(),
            },
        );
        h.selectable = h
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.oid.as_ref().map(|_| i))
            .collect();
        h.navigate(Movement::Home);
        assert_eq!(h.selected, 1);
        h.navigate(Movement::Up);
        assert_eq!(h.selected, 1);
        h.visible_range(2);
        h.navigate(Movement::PageDown);
        assert_eq!(h.selected, 3);
        h.navigate(Movement::PageUp);
        assert_eq!(h.selected, 1);
        h.replace(vec![], 128);
        assert!(h.exhausted);
        assert!(h.notice().unwrap().contains("empty"));
    }
    #[tokio::test]
    async fn merge_prefixes_preserve_commits_and_connectors() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-qb", "main"]);
        let commit = || {
            run(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "commit",
            ])
        };
        commit();
        run(&["branch", "side"]);
        for _ in 0..80 {
            commit();
        }
        run(&["checkout", "-q", "side"]);
        for _ in 0..80 {
            run(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "side commit",
            ]);
        }
        run(&["checkout", "-q", "main"]);
        run(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "merge",
            "--no-ff",
            "-qm",
            "merge",
            "side",
        ]);
        let short = crate::git::history(dir.path(), 128).await.unwrap();
        let full = crate::git::history(dir.path(), 256).await.unwrap();
        assert!(full.len() > 128);
        assert_eq!(short.len(), 128);
        assert_eq!(short, full[..128]);
        let short = construct(short, &AtomicBool::new(false)).unwrap().unwrap();
        let full = construct(full, &AtomicBool::new(false)).unwrap().unwrap();
        assert_eq!(
            short.rows[..short.rows.len() - 1],
            full.rows[..short.rows.len() - 1]
        );
        assert!(full.rows.iter().any(|row| row.oid.is_none()));
    }
    #[tokio::test]
    async fn rendered_states_viewport_resize_and_graph_shortcuts() {
        use crate::tui::{Action, View, draw, handle_key};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use ratatui::{Terminal, backend::TestBackend};
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut view = View {
            drawer_open: true,
            drawer_git: true,
            dialog_area: true,
            history: History::with_backend(Arc::new(Controlled(tx))),
            git_focus: true,
            ..View::default()
        };
        let mut browser = crate::browser::Browser::new(vec![]);
        crate::tui::select_git_fixture(&mut browser, "/repo");
        tick(&mut view.history).await;
        let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
        let text = |terminal: &Terminal<TestBackend>| -> String {
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect()
        };
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        assert!(text(&terminal).contains("loading…"));
        rx.recv().await.unwrap().1.send(Ok(rows(128))).unwrap();
        finish(&mut view.history).await;
        view.history.navigate(Movement::End);
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        assert!(text(&terminal).contains("commit 127"));
        assert!(!text(&terminal).contains("commit 0 "));
        let selected = view.history.rows[view.history.selected].oid.clone();
        terminal.backend_mut().resize(100, 18);
        terminal
            .resize(ratatui::layout::Rect::new(0, 0, 100, 18))
            .unwrap();
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        assert_eq!(view.history.rows[view.history.selected].oid, selected);
        assert!(text(&terminal).contains("commit 127"));
        assert!(matches!(
            handle_key(
                &mut browser,
                &mut view,
                KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)
            ),
            Action::Refresh
        ));
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
        );
        assert!(view.help);
        view.help = false;
        view.history.error = Some("offline".into());
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        assert!(text(&terminal).contains("offline"));
        assert!(text(&terminal).contains("commit 127"));
        view.history.replace(vec![], 128);
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        assert!(text(&terminal).contains("Git: empty"));
        view.history.head = Some(crate::git::Head {
            oid: None,
            branch: Some("new-branch".into()),
        });
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        assert!(text(&terminal).contains("no commits yet"));
        view.history.replace(rows(8), 128);
        view.history.head = Some(crate::git::Head {
            oid: Some(format!("{:040x}", 3)),
            branch: None,
        });
        view.history.selected = 2;
        terminal
            .resize(ratatui::layout::Rect::new(0, 0, 140, 40))
            .unwrap();
        terminal.backend_mut().resize(140, 40);
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let screen = text(&terminal);
        assert!(!screen.contains("Git history"));
        assert!(!screen.contains("detached HEAD"));
        assert!(screen.contains("[HEAD] commit 3"));
        assert!(screen.contains("> ●  commit 2"));
        assert_eq!(screen.matches("[HEAD]").count(), 1);
    }
    type HeadReply = oneshot::Sender<Result<crate::git::Head, String>>;
    struct CheckoutBackend {
        heads: mpsc::UnboundedSender<HeadReply>,
        reads: mpsc::UnboundedSender<(usize, Option<String>, Reply)>,
    }
    impl Backend for CheckoutBackend {
        fn head(&self, _: PathBuf) -> BackendFuture<Result<crate::git::Head, String>> {
            let (tx, rx) = oneshot::channel();
            self.heads.send(tx).unwrap();
            Box::pin(async move { rx.await.unwrap() })
        }
        fn history(
            &self,
            path: PathBuf,
            limit: usize,
        ) -> BackendFuture<Result<Vec<CommitRecord>, String>> {
            self.history_at(path, limit, None)
        }
        fn history_at(
            &self,
            _: PathBuf,
            limit: usize,
            head: Option<String>,
        ) -> BackendFuture<Result<Vec<CommitRecord>, String>> {
            let (tx, rx) = oneshot::channel();
            self.reads.send((limit, head, tx)).unwrap();
            Box::pin(async move { rx.await.unwrap().map(input_records) })
        }
    }
    async fn pump(h: &mut History) {
        tokio::task::yield_now().await;
        tick(h).await;
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while h.build.is_some() {
                tokio::task::yield_now().await;
                tick(h).await;
            }
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn navigation_readiness_includes_empty_and_failed_destinations() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut h = History::with_backend(Arc::new(Controlled(tx)));
        assert!(!h.navigation_ready());
        tick(&mut h).await;
        rx.recv().await.unwrap().1.send(Ok(vec![])).unwrap();
        finish(&mut h).await;
        assert!(h.navigation_ready());
        assert!(h.rows.is_empty());
        h.tick(Some("/destination".into()), 0, true, 20).await;
        assert!(!h.navigation_ready());
        rx.recv()
            .await
            .unwrap()
            .1
            .send(Err("unavailable".into()))
            .unwrap();
        tokio::task::yield_now().await;
        h.tick(Some("/destination".into()), 0, true, 20).await;
        assert!(h.navigation_ready());
        assert!(h.error.is_some());
    }

    #[tokio::test]
    async fn follows_old_head_manual_refresh_and_resume() {
        let (htx, mut heads) = mpsc::unbounded_channel();
        let (rtx, mut reads) = mpsc::unbounded_channel();
        let mut h = History::with_backend(Arc::new(CheckoutBackend {
            heads: htx,
            reads: rtx,
        }));
        let oid = format!("{:040x}", 180);
        let head = crate::git::Head {
            oid: Some(oid.clone()),
            branch: Some("feature".into()),
        };
        h.checkout(Some("/checkout".into()), false).await;
        tick(&mut h).await;
        assert!(!h.navigation_ready());
        heads.recv().await.unwrap().send(Ok(head.clone())).unwrap();
        pump(&mut h).await;
        let (limit, pin, reply) = reads.recv().await.unwrap();
        assert_eq!(limit, 128);
        assert_eq!(pin, Some(oid.clone()));
        reply.send(Ok(rows(128))).unwrap();
        pump(&mut h).await;
        let (limit, _, reply) = reads.recv().await.unwrap();
        assert_eq!(limit, 256);
        assert!(h.notice().unwrap().contains("locating HEAD"));
        assert!(!h.navigation_ready());
        reply.send(Ok(rows(220))).unwrap();
        finish(&mut h).await;
        assert!(h.navigation_ready());
        assert_eq!(h.selected, 180);
        assert!(h.is_head(&h.rows[180]));
        h.navigate(Movement::Up);
        assert!(!h.following);
        assert_eq!(h.selected, 179);
        h.checkout(Some("/checkout".into()), false).await;
        assert!(!h.following);
        h.tick(Some("/repo".into()), 0, false, 20).await;
        assert!(!h.loading());
        h.tick(Some("/repo".into()), 0, true, 20).await;
        heads.recv().await.unwrap().send(Ok(head.clone())).unwrap();
        pump(&mut h).await;
        reads.recv().await.unwrap().2.send(Ok(rows(220))).unwrap();
        finish(&mut h).await;
        assert_eq!(h.selected, 179);
        assert!(!h.following);
        h.tick(Some("/repo".into()), 1, true, 20).await;
        heads.recv().await.unwrap().send(Ok(head.clone())).unwrap();
        tokio::task::yield_now().await;
        h.tick(Some("/repo".into()), 1, true, 20).await;
        reads.recv().await.unwrap().2.send(Ok(rows(220))).unwrap();
        tokio::task::yield_now().await;
        h.tick(Some("/repo".into()), 1, true, 20).await;
        assert_eq!(h.selected, 179);
        assert!(!h.following);
        h.follow();
        h.tick(Some("/repo".into()), 1, true, 20).await;
        heads.recv().await.unwrap().send(Ok(head)).unwrap();
        tokio::task::yield_now().await;
        h.tick(Some("/repo".into()), 1, true, 20).await;
        reads.recv().await.unwrap().2.send(Ok(rows(220))).unwrap();
        tokio::task::yield_now().await;
        h.tick(Some("/repo".into()), 1, true, 20).await;
        while h.build.is_some() {
            tokio::task::yield_now().await;
            h.tick(Some("/repo".into()), 1, true, 20).await;
        }
        assert_eq!(h.selected, 180);
        assert!(h.following);
        h.navigate(Movement::Home);
        h.checkout(Some("/checkout".into()), true).await;
        assert!(h.following);
    }
    #[tokio::test]
    async fn checkout_switch_and_manual_navigation_cancel_head_search() {
        let (htx, mut heads) = mpsc::unbounded_channel();
        let (rtx, mut reads) = mpsc::unbounded_channel();
        let mut h = History::with_backend(Arc::new(CheckoutBackend {
            heads: htx,
            reads: rtx,
        }));
        h.checkout(Some("/one".into()), false).await;
        tick(&mut h).await;
        let reply = heads.recv().await.unwrap();
        h.checkout(Some("/two".into()), false).await;
        assert!(reply.is_closed());
        tick(&mut h).await;
        heads
            .recv()
            .await
            .unwrap()
            .send(Ok(crate::git::Head {
                oid: Some(format!("{:040x}", 180)),
                branch: None,
            }))
            .unwrap();
        pump(&mut h).await;
        reads.recv().await.unwrap().2.send(Ok(rows(128))).unwrap();
        pump(&mut h).await;
        let (_, _, reply) = reads.recv().await.unwrap();
        h.navigate(Movement::Home);
        tick(&mut h).await;
        assert!(reply.is_closed());
        assert!(!h.following);
        assert_eq!(h.selectable.len(), 128);
        tick(&mut h).await;
        assert!(reads.try_recv().is_err());
        h.follow();
        tick(&mut h).await;
        heads
            .recv()
            .await
            .unwrap()
            .send(Err("missing checkout".into()))
            .unwrap();
        pump(&mut h).await;
        assert!(h.error.is_some());
        assert_eq!(h.selectable.len(), 128);
        assert!(!h.loading());
        tick(&mut h).await;
        assert!(heads.try_recv().is_err());
    }
    #[tokio::test]
    async fn native_head_handles_unborn_bare_and_unreachable_detached_commit() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(&["init", "-qb", "main"]);
        assert_eq!(
            crate::git::head(dir.path()).await.unwrap(),
            crate::git::Head {
                oid: None,
                branch: Some("main".into())
            }
        );
        run(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "root",
        ]);
        let linked = dir.path().join("linked");
        run(&[
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
        ]);
        let result = std::process::Command::new("git")
            .arg("-C")
            .arg(&linked)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "detached-only",
            ])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(result.status.success());
        let head = crate::git::head(&linked).await.unwrap();
        assert!(head.branch.is_none());
        let refs = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["for-each-ref", "--format=%(objectname)"])
            .output()
            .unwrap();
        assert!(
            !String::from_utf8_lossy(&refs.stdout)
                .lines()
                .any(|oid| Some(oid) == head.oid.as_deref())
        );
        assert!(
            crate::git::history_at(dir.path(), 128, head.oid.as_deref())
                .await
                .unwrap()
                .iter()
                .any(|r| Some(&r.oid) == head.oid.as_ref())
        );
        let bare = dir.path().join("bare.git");
        run(&["init", "--bare", "-q", bare.to_str().unwrap()]);
        assert!(crate::git::checkout_path(&bare).await.unwrap().is_none());
    }
    struct RefBackend {
        refs: mpsc::UnboundedSender<oneshot::Sender<Result<crate::git::References, String>>>,
        reads: mpsc::UnboundedSender<(usize, Reply)>,
    }
    impl Backend for RefBackend {
        fn references(&self, _: PathBuf) -> BackendFuture<Result<crate::git::References, String>> {
            let (tx, rx) = oneshot::channel();
            self.refs.send(tx).unwrap();
            Box::pin(async move { rx.await.unwrap() })
        }
        fn history(
            &self,
            _: PathBuf,
            limit: usize,
        ) -> BackendFuture<Result<Vec<CommitRecord>, String>> {
            let (tx, rx) = oneshot::channel();
            self.reads.send((limit, tx)).unwrap();
            Box::pin(async move { rx.await.unwrap().map(input_records) })
        }
    }
    #[tokio::test]
    async fn references_cache_expand_fail_recover_and_reject_obsolete() {
        let (tx, mut refs) = mpsc::unbounded_channel();
        let (reads_tx, mut reads) = mpsc::unbounded_channel();
        let mut h = History::with_backend(Arc::new(RefBackend {
            refs: tx,
            reads: reads_tx,
        }));
        let oid = format!("{:040x}", 0);
        let labels = crate::git::References::from([(
            oid.clone(),
            vec![crate::git::RefLabel {
                kind: crate::git::RefKind::Local,
                name: "main".into(),
            }],
        )]);
        tick(&mut h).await;
        refs.recv().await.unwrap().send(Ok(labels.clone())).unwrap();
        reads.recv().await.unwrap().1.send(Ok(rows(128))).unwrap();
        finish(&mut h).await;
        h.navigate(Movement::End);
        tick(&mut h).await;
        assert!(refs.try_recv().is_err());
        reads.recv().await.unwrap().1.send(Ok(rows(200))).unwrap();
        finish(&mut h).await;
        assert_eq!(h.references, labels);
        h.tick(Some("/repo".into()), 1, true, 20).await;
        refs.recv()
            .await
            .unwrap()
            .send(Err("offline".into()))
            .unwrap();
        reads.recv().await.unwrap().1.send(Ok(rows(200))).unwrap();
        tokio::task::yield_now().await;
        h.tick(Some("/repo".into()), 1, true, 20).await;
        assert_eq!(h.references, labels);
        assert!(h.notice().unwrap().contains("references unavailable/stale"));
        assert_eq!(h.selectable.len(), 200);
        h.tick(Some("/repo".into()), 2, true, 20).await;
        refs.recv()
            .await
            .unwrap()
            .send(Ok(crate::git::References::new()))
            .unwrap();
        reads.recv().await.unwrap().1.send(Ok(rows(200))).unwrap();
        tokio::task::yield_now().await;
        h.tick(Some("/repo".into()), 2, true, 20).await;
        assert!(h.references.is_empty());
        assert!(h.reference_error.is_none());
        h.tick(Some("/repo".into()), 3, true, 20).await;
        let old = refs.recv().await.unwrap();
        let old_read = reads.recv().await.unwrap().1;
        h.tick(Some("/new".into()), 4, true, 20).await;
        assert!(old.is_closed());
        assert!(old_read.is_closed());
        assert!(h.references.is_empty());
        h.shutdown().await;
    }
    #[test]
    fn worktree_markers_follow_branch_identity_and_invalidate_width() {
        use crate::git::{RefKind, RefLabel, Repository, Worktree};
        let mut browser = crate::browser::Browser::new(vec![]);
        let mut h = History::default();
        h.replace(rows(1), 128);
        let wt = |name: Option<&str>| Worktree {
            path: "/unused".into(),
            head: Some("shared-commit".into()),
            branch: name.map(str::to_owned),
            bare: false,
            locked: false,
            branch_status: None,
            prunable: false,
        };
        let mut repo = Repository {
            remote_name: Some("project".into()),
            common_dir: "/repo/.git".into(),
            git_dir: "/repo/.git".into(),
            worktrees: vec![
                wt(Some("refs/heads/main")),
                wt(Some("refs/heads/feature/界")),
                wt(None),
            ],
        };
        h.references.insert(
            h.rows[0].oid.clone().unwrap(),
            vec![
                RefLabel {
                    kind: RefKind::Local,
                    name: "main".into(),
                },
                RefLabel {
                    kind: RefKind::Local,
                    name: "feature/界".into(),
                },
                RefLabel {
                    kind: RefKind::Local,
                    name: "ordinary".into(),
                },
                RefLabel {
                    kind: RefKind::Remote,
                    name: "feature/界".into(),
                },
                RefLabel {
                    kind: RefKind::Tag,
                    name: "feature/界".into(),
                },
            ],
        );
        let refs = |h: &History| {
            h.reference_lines(h.rows[0].oid.as_deref().unwrap(), 200)
                .remove(0)
        };
        let original_width = refs(&h).width();
        let revision = h.reference_revision;
        h.set_worktrees(Some(&repo), &browser);
        assert_ne!(h.reference_revision, revision);
        let text = |h: &History| refs(h).to_string();
        assert!(
            text(&h).contains(
                "[◇ feature/界] [ordinary] [remote: feature/界] [tag: feature/界] [main]"
            )
        );
        let spans = h
            .reference_lines(h.rows[0].oid.as_deref().unwrap(), 200)
            .remove(0)
            .spans;
        assert!(
            spans
                .iter()
                .any(|s| s.content == "◇" && s.style.fg == Some(crate::git_render::WORKTREE_COLOR))
        );
        assert!(
            spans.iter().any(|s| s.content == "feature/界"
                && s.style.fg == Some(crate::git_render::BRANCH_COLOR))
        );
        assert_eq!(refs(&h).width(), original_width + 2);
        use crate::git::BranchStatus;
        repo.worktrees[0].branch_status = Some(BranchStatus::Default);
        for (status, glyph) in [
            (BranchStatus::Open, "⑂"),
            (BranchStatus::Merged, "⑃"),
            (BranchStatus::Open, "⑂"),
        ] {
            repo.worktrees[1].branch_status = Some(status.clone());
            let revision = h.reference_revision;
            h.set_worktrees(Some(&repo), &browser);
            assert_ne!(revision, h.reference_revision);
            assert_eq!(
                text(&h),
                format!(
                    "[{glyph} feature/界] [ordinary] [remote: feature/界] [tag: feature/界] [⑃ main]"
                )
            );
            let lines = h.reference_lines(h.rows[0].oid.as_deref().unwrap(), h.graph_width + 5);
            assert!(lines.iter().all(|line| line.width() <= 3));
            let narrow_spans: Vec<_> = lines.iter().flat_map(|line| &line.spans).collect();
            let icons: Vec<_> = narrow_spans
                .iter()
                .filter(|s| matches!(s.content.as_ref(), "⑂" | "⑃"))
                .collect();
            assert_eq!(icons.len(), 2);
            assert_eq!(
                icons[1].style,
                Style::default().fg(Color::Red).add_modifier(Modifier::DIM)
            );
            assert_eq!(
                icons[0].style,
                if status == BranchStatus::Open {
                    Style::default().fg(crate::activity_animation::LAVENDER)
                } else {
                    Style::default()
                }
            );
        }
        browser
            .repository_errors
            .insert(repo.common_dir.clone(), "unavailable".into());
        h.set_worktrees(Some(&repo), &browser);
        assert!(text(&h).starts_with("[◇ feature/界]"));
        browser.repository_errors.clear();
        repo.worktrees[0].branch_status = None;
        repo.worktrees[1].branch_status = None;
        repo.worktrees[1].branch = Some("refs/heads/ordinary".into());
        h.set_worktrees(Some(&repo), &browser);
        assert!(text(&h).contains("[feature/界] [◇ ordinary]"));
        repo.worktrees.truncate(1);
        h.set_worktrees(Some(&repo), &browser);
        assert!(!text(&h).contains('◇'));
        assert_eq!(refs(&h).width(), original_width);
        repo.worktrees.push(wt(Some("refs/heads/ordinary")));
        h.set_worktrees(Some(&repo), &browser);
        h.set_worktrees(None, &browser);
        assert!(!text(&h).contains('◇'));
    }

    #[test]
    fn dirty_main_branch_has_amber_suffix_and_correct_width() {
        use crate::git::{RefKind, RefLabel, Repository, Worktree};
        let mut h = History::default();
        h.replace(rows(1), 128);
        h.references.insert(
            h.rows[0].oid.clone().unwrap(),
            vec![
                RefLabel {
                    kind: RefKind::Local,
                    name: "main".into(),
                },
                RefLabel {
                    kind: RefKind::Remote,
                    name: "main".into(),
                },
            ],
        );
        let repository = Repository {
            remote_name: Some("project".into()),
            common_dir: "/main/.git".into(),
            git_dir: "/main/.git".into(),
            worktrees: vec![Worktree {
                path: "/main".into(),
                branch: Some("refs/heads/main".into()),
                head: None,
                bare: false,
                locked: false,
                branch_status: None,
                prunable: false,
            }],
        };
        let refs = |h: &History| {
            h.reference_lines(h.rows[0].oid.as_deref().unwrap(), 200)
                .remove(0)
        };
        let clean_width = refs(&h).width();
        let statuses = std::collections::BTreeMap::from([(
            PathBuf::from("/main"),
            Ok(crate::worktree_status::Counts {
                untracked: 1,
                ..Default::default()
            }),
        )]);
        h.set_status(Some(&repository), &statuses);
        let spans = h
            .reference_lines(h.rows[0].oid.as_deref().unwrap(), 200)
            .remove(0)
            .spans;
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("[remote: main] [main *]"));
        assert!(!text.contains('◇'));
        assert!(
            spans
                .iter()
                .any(|s| s.content == "*" && s.style.fg == Some(crate::git_render::DIRTY_COLOR))
        );
        assert_eq!(refs(&h).width(), clean_width + 2);
        h.set_status(None, &statuses);
        assert_eq!(refs(&h).width(), clean_width);
    }

    #[test]
    fn reference_wrapping_lists_local_main_and_master_last() {
        use crate::git::{RefKind, RefLabel};
        let mut h = History::default();
        let labels: Vec<_> = [
            (RefKind::Local, "alpha"),
            (RefKind::Local, "master"),
            (RefKind::Local, "main"),
            (RefKind::Local, "zeta"),
            (RefKind::Remote, "origin/main"),
            (RefKind::Tag, "main"),
        ]
        .into_iter()
        .map(|(kind, name)| RefLabel {
            kind,
            name: name.into(),
        })
        .collect();
        h.set_references(std::collections::BTreeMap::from([
            ("both".into(), labels.clone()),
            (
                "master-only".into(),
                [&labels[0], &labels[1]].into_iter().cloned().collect(),
            ),
        ]));
        let lines = |oid| {
            h.reference_lines(oid, 17)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            lines("both"),
            [
                "[alpha] [zeta]",
                "[remote: origin",
                "/main]",
                "[tag: main]",
                "[main] [master]"
            ]
        );
        assert_eq!(lines("master-only"), ["[alpha]", "[master]"]);
    }

    #[test]
    fn reference_wrapping_keeps_labels_and_graphemes_together() {
        use crate::git::{RefKind, RefLabel};
        let mut h = History::default();
        h.graph_width = 3;
        assert!(h.reference_lines("commit", 20).is_empty());
        let long_name = "long/界e\u{301}👩‍💻-branch";
        h.set_references(std::collections::BTreeMap::from([(
            "commit".into(),
            ["a", "b", long_name, "c"]
                .into_iter()
                .map(|name| RefLabel {
                    kind: RefKind::Local,
                    name: name.into(),
                })
                .collect(),
        )]));
        let lines = h.reference_lines("commit", 13);
        let contents: Vec<_> = lines.iter().map(ToString::to_string).collect();
        assert_eq!(contents.first().unwrap(), "[a] [b]");
        assert_eq!(contents[1..].concat(), format!("[{long_name}][c]"));
        assert!(contents.iter().any(|part| part.contains("e\u{301}👩‍💻")));
        assert!(lines.iter().all(|line| h.reference_line_width(line) <= 13));
    }

    #[test]
    fn horizontal_scrolling_preserves_selection_and_styles() {
        use crate::git::{RefKind, RefLabel};
        let mut h = History::default();
        h.replace(rows(2), 128);
        h.rows[0].subject = "wide 界 text ".repeat(30);
        h.head = Some(crate::git::Head {
            oid: h.rows[0].oid.clone(),
            branch: Some("main".into()),
        });
        h.following = true;
        h.references.insert(
            h.rows[0].oid.clone().unwrap(),
            vec![
                RefLabel {
                    kind: RefKind::Local,
                    name: "main".into(),
                },
                RefLabel {
                    kind: RefKind::Remote,
                    name: "origin/main".into(),
                },
                RefLabel {
                    kind: RefKind::Tag,
                    name: "v1".into(),
                },
            ],
        );
        let text: String = h
            .row_spans(&h.rows[0])
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(text.contains("[HEAD] wide 界 text"));
        let spans = h
            .reference_lines(h.rows[0].oid.as_deref().unwrap(), 200)
            .remove(0)
            .spans;
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "[remote: origin/main] [tag: v1] [main]");
        assert!(
            spans
                .iter()
                .any(|s| s.content == "[main]"
                    && s.style.fg == Some(crate::git_render::BRANCH_COLOR))
        );
        h.scroll_horizontal(true);
        h.clamp_horizontal(50);
        assert_eq!(h.horizontal.get(), 4);
        assert!(!h.following);
        assert_eq!(h.selected, 0);
        h.scroll_horizontal(false);
        assert_eq!(h.horizontal.get(), 0);
        h.scroll_horizontal(true);
        h.clamp_horizontal(10000);
        assert_eq!(h.horizontal.get(), 0);
        h.scroll_horizontal(true);
        h.follow();
        assert_eq!(h.horizontal.get(), 0);
    }
    #[tokio::test]
    async fn cached_graph_is_reused_for_navigation_resize_and_idle() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut h = History::with_backend(Arc::new(Controlled(tx)));
        tick(&mut h).await;
        rx.recv().await.unwrap().1.send(Ok(rows(100))).unwrap();
        finish(&mut h).await;
        let builds = h.builds_started;
        let pointer = h.rows.as_ptr();
        for width in [20, 80, 200].into_iter().cycle().take(30) {
            h.navigate(Movement::Down);
            h.navigate(Movement::Up);
            h.scroll_horizontal(true);
            h.clamp_horizontal(width);
            for i in h.visible_range(12) {
                let _ = h.row_spans(&h.rows[i]);
            }
            tick(&mut h).await;
        }
        h.request_refresh();
        tick(&mut h).await;
        rx.recv().await.unwrap().1.send(Ok(rows(100))).unwrap();
        finish(&mut h).await;
        assert_eq!(h.builds_started, builds);
        assert_eq!(h.rows.as_ptr(), pointer);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn shutdown_joins_construction_and_never_publishes_obsolete_snapshot() {
        let mut h = History::default();
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let exited = Arc::new(AtomicBool::new(false));
        let finished = exited.clone();
        let (started_tx, started_rx) = oneshot::channel();
        let handle = tokio::task::spawn_blocking(move || {
            let _ = started_tx.send(());
            while !signal.load(Ordering::Relaxed) {
                std::thread::yield_now();
            }
            // Even a completed result from obsolete work must be discarded.
            finished.store(true, Ordering::Relaxed);
            construct(input_records(rows(3)), &AtomicBool::new(false))
        });
        h.build = Some(BuildTask {
            token: h.token,
            limit: 128,
            cancel,
            handle,
        });
        started_rx.await.unwrap();
        h.shutdown().await;
        assert!(exited.load(Ordering::Relaxed));
        assert!(h.rows.is_empty());
        assert!(!h.loading());
    }

    #[test]
    fn cancelled_snapshot_is_not_published() {
        assert!(
            construct(input_records(rows(100)), &AtomicBool::new(true))
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn scroll_indicators_distinguish_commits_boundaries_and_loadable_history() {
        let mut h = History::default();
        assert_eq!(h.scroll_availability(&(0..10)), (false, false));
        h.replace(rows(20), 128);
        assert_eq!(h.scroll_availability(&(0..5)), (false, true));
        assert_eq!(h.scroll_availability(&(5..10)), (true, true));
        assert_eq!(h.scroll_availability(&(15..20)), (true, false));
        assert_eq!(h.scroll_availability(&(0..20)), (false, false));
        h.exhausted = false;
        assert_eq!(h.scroll_availability(&(0..20)), (false, true));
        h.error = Some("offline".into());
        assert_eq!(h.scroll_availability(&(15..20)), (true, true));
        h.exhausted = true;
        // Unresolved ancestry and connectors are not selectable commits.
        h.rows.push(GraphRow {
            stash: None,
            graph: "┊".into(),
            graph_spans: vec![],
            oid: None,
            parents: vec![],
            subject: String::new(),
        });
        assert_eq!(h.scroll_availability(&(0..20)), (false, false));
        h.selected = 15;
        let range = h.visible_range(5);
        assert_eq!(h.scroll_availability(&range), (true, true));
        assert_eq!(h.selected, 15);
        assert_eq!(h.builds_started, 0);
        h.replace(vec![], 128);
        assert_eq!(h.scroll_availability(&(0..5)), (false, false));
    }

    #[test]
    fn graph_reuses_the_scrollbar_width_until_layout_changes() {
        let mut history = History::default();
        history.replace(rows(100), 101);
        history.following = false;
        let browser = crate::browser::Browser::new(vec![]);
        let mut presentation = crate::git_sessions::Presentation::default();
        let calls = Cell::new(0);
        let retained = || {
            calls.set(calls.get() + 1);
            std::iter::empty()
        };
        assert_eq!(presentation.fit(&browser, &history, retained, 40, 20).0, 39);
        history.selected = 50;
        calls.set(0);
        let (width, range) = presentation.fit(&browser, &history, retained, 40, 20);
        assert_eq!(calls.get(), 1);
        assert_eq!(width, 39);
        assert!(range.contains(&50));
        assert_eq!(
            presentation.fit(&browser, &history, retained, 40, 110).0,
            40
        );
        assert_eq!(presentation.fit(&browser, &history, retained, 50, 20).0, 49);
        history.replace(rows(5), 6);
        assert_eq!(presentation.fit(&browser, &history, retained, 50, 20).0, 50);
    }

    #[test]
    #[ignore = "manual cached scrolling performance comparison"]
    fn cached_scroll_render_cost() {
        use crate::tui::{View, draw};
        use ratatui::{Terminal, backend::TestBackend};
        let mut view = View {
            drawer_open: true,
            drawer_git: true,
            dialog_area: true,
            ..View::default()
        };
        view.history.path = Some("/repo".into());
        view.history.replace(rows(30_000), 30_001);
        view.history.following = false;
        let mut browser = crate::browser::Browser::new(vec![]);
        crate::tui::select_git_fixture(&mut browser, "/repo");
        let mut terminal = Terminal::new(TestBackend::new(160, 40)).unwrap();
        for sample in 0..9 {
            let start = std::time::Instant::now();
            for step in 0..1000 {
                view.history.selected = 10_000 + if step < 500 { step } else { 1000 - step };
                terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
            }
            eprintln!("cached scroll sample {sample}: {:?}", start.elapsed());
        }
    }

    #[tokio::test]
    async fn border_counter_and_scrollbar_survive_resize_and_clear_at_boundaries() {
        use crate::tui::{View, draw};
        use ratatui::{
            Terminal,
            backend::TestBackend,
            layout::Rect,
            style::{Color, Modifier},
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut view = View {
            drawer_open: true,
            drawer_git: true,
            dialog_area: true,
            history: History::with_backend(Arc::new(Controlled(tx))),
            ..View::default()
        };
        let mut browser = crate::browser::Browser::new(vec![]);
        crate::tui::select_git_fixture(&mut browser, "/repo");
        tick(&mut view.history).await;
        rx.recv().await.unwrap().1.send(Ok(rows(80))).unwrap();
        finish(&mut view.history).await;
        view.history.head = Some(crate::git::Head {
            oid: view.history.rows[40].oid.clone(),
            branch: Some("界long-branch".repeat(40)),
        });
        view.history.following = true;
        let mut terminal = Terminal::new(TestBackend::new(160, 40)).unwrap();
        for (width, height, focused) in [(160, 40, false), (100, 18, true), (40, 18, false)] {
            terminal.backend_mut().resize(width, height);
            terminal.resize(Rect::new(0, 0, width, height)).unwrap();
            view.git_focus = true;
            view.git_details_focused = !focused;
            for selected in [40, 0, 79] {
                view.history.selected = selected;
                view.history.top.set(selected.saturating_sub(2));
                terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
                let buffer = terminal.backend().buffer();
                let has_arrow = |symbol| {
                    buffer.content.iter().any(|cell| {
                        cell.symbol() == symbol
                            && cell.fg == Color::Cyan
                            && cell.modifier.contains(Modifier::BOLD)
                    })
                };
                assert_eq!(has_arrow("↑"), selected != 0);
                assert_eq!(has_arrow("↓"), selected != 79);
                let top = view.git_sessions.borrow().top;
                let mut indicators = vec![top.to_string()];
                if selected != 0 {
                    indicators.push("↑".into());
                }
                if selected != 79 {
                    indicators.push("↓".into());
                }
                let expected_counter = format!(" {} ", indicators.join(" "));
                let area = crate::tui::workspace_content(Rect::new(0, 0, width, height));
                let right = (area.x..area.right())
                    .find(|&x| buffer[(x, area.y)].symbol() == "│")
                    .unwrap_or(area.right());
                let title: String = (area.x..right)
                    .map(|x| buffer[(x, area.y)].symbol())
                    .collect();
                assert!(
                    title.starts_with(if focused {
                        "› Git Worktrees"
                    } else {
                        "Git Worktrees"
                    }),
                    "{title}"
                );
                assert!(title.ends_with(&expected_counter), "{title}");
                let counter = &buffer[(right - 2, area.y)];
                assert_eq!(counter.fg, Color::Cyan);
                assert!(counter.modifier.contains(Modifier::BOLD));
                let track = area.y + 1..area.bottom();
                let thumb: Vec<_> = track
                    .clone()
                    .filter(|y| {
                        assert_eq!(buffer[(right, *y)].symbol(), "│");
                        let cell = &buffer[(right - 1, *y)];
                        assert_eq!(cell.symbol(), "🮇");
                        cell.fg == Color::Rgb(112, 112, 112)
                    })
                    .collect();
                assert!(!thumb.is_empty());
                if selected == 0 {
                    assert_eq!(thumb.first(), Some(&track.start));
                }
                if selected == 79 {
                    assert_eq!(thumb.last(), Some(&(track.end - 1)));
                }
                assert_eq!(view.history.selected, selected);
                assert!(view.history.following);
            }
        }
        view.history.replace(rows(1), 128);
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        assert!(
            !terminal
                .backend()
                .buffer()
                .content
                .iter()
                .any(|c| matches!(c.symbol(), "↑" | "↓")
                    && c.fg == Color::Cyan
                    && c.modifier.contains(Modifier::BOLD))
        );
        assert_eq!(view.git_sessions.borrow().commits_above(0), Some(0));
        view.history.replace(vec![], 128);
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        assert_eq!(view.git_sessions.borrow().commits_above(0), None);
        assert_eq!(view.history.builds_started, 1);
        assert!(rx.try_recv().is_err());
    }
}
