//! On-demand commit details with a compact overview and dedicated file/metadata views.
use crate::{
    error_dialog::{ErrorDialog, Event},
    info_content::{local_date, wrap},
    modal::{self, Button},
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use std::path::{Path, PathBuf};
use tokio::task::JoinHandle;
use unicode_width::UnicodeWidthStr;

const HASH_BUTTON: usize = 2;
pub(crate) const PANEL_MIN_WIDTH: u16 = 32;
pub(crate) const PANEL_MIN_HEIGHT: u16 = 14;

struct FileChange {
    path: String,
    added: Option<u64>,
    removed: Option<u64>,
}
struct Details {
    repository: PathBuf,
    oid: String,
    parents: String,
    author: String,
    authored: String,
    committer: String,
    committed: String,
    refs: String,
    message: String,
    files: Vec<FileChange>,
}
impl Details {
    fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or("Untitled commit")
    }
    fn totals(&self) -> (u64, u64) {
        self.files.iter().fold((0, 0), |(a, r), f| {
            (
                a.saturating_add(f.added.unwrap_or(0)),
                r.saturating_add(f.removed.unwrap_or(0)),
            )
        })
    }
    fn metadata(&self) -> Vec<(&str, String)> {
        vec![
            ("Commit", self.oid.clone()),
            (
                "Parents",
                if self.parents.is_empty() {
                    "None · root commit".into()
                } else {
                    self.parents.replace(' ', "\n")
                },
            ),
            ("Author", self.author.clone()),
            ("Author date", self.authored.clone()),
            ("Committer", self.committer.clone()),
            ("Commit date", self.committed.clone()),
            (
                "Refs",
                if self.refs.is_empty() {
                    "No named refs".into()
                } else {
                    self.refs.clone()
                },
            ),
            ("Repository", self.repository.display().to_string()),
        ]
    }
    fn report(&self) -> String {
        let mut report = self
            .metadata()
            .into_iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join("\n");
        report.push_str(&format!(
            "\n\n{}\n\nFiles changed: {}\n",
            self.message,
            self.files.len()
        ));
        for file in &self.files {
            report.push_str(&format!(
                "{}  {}\n",
                file.path,
                match (file.added, file.removed) {
                    (Some(a), Some(r)) => format!("+{a} -{r}"),
                    _ => "Binary".into(),
                }
            ));
        }
        if self.parents.split_whitespace().count() > 1 {
            report.push_str("Changes compared with the first parent.\n");
        }
        report
    }
    fn lines(&self, tab: usize, width: usize) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        let muted = Style::default().add_modifier(Modifier::DIM);
        match tab {
            1 => {
                section(&mut lines, "MESSAGE");
                let body = self
                    .message
                    .split_once('\n')
                    .map_or("", |(_, body)| body.trim_start());
                // Preserve long subjects in the scrollable body as well as the fixed heading.
                let body = if wrap(self.subject(), width).len() > 3 {
                    &self.message
                } else {
                    body
                };
                append(
                    &mut lines,
                    if body.is_empty() {
                        "No extended commit message."
                    } else {
                        body
                    },
                    width,
                    if body.is_empty() {
                        muted
                    } else {
                        Style::default()
                    },
                );
                lines.push(Line::default());
                section(&mut lines, "AUTHORED");
                append(&mut lines, &self.author, width, Style::default());
                append(&mut lines, &self.authored, width, muted);
                if !self.refs.is_empty() {
                    lines.push(Line::default());
                    section(&mut lines, "REFERENCES");
                    append(
                        &mut lines,
                        &self.refs,
                        width,
                        Style::default().fg(crate::git_render::BRANCH_COLOR),
                    );
                }
            }
            0 => {
                if self.parents.split_whitespace().count() > 1 {
                    append(&mut lines, "Compared with the first parent", width, muted);
                    lines.push(Line::default());
                }
                if self.files.is_empty() {
                    append(&mut lines, "No file changes in this commit.", width, muted);
                }
                let table = width >= 60
                    && self.files.iter().all(|file| {
                        file.added.unwrap_or(0) < 10_000_000
                            && file.removed.unwrap_or(0) < 10_000_000
                    });
                let path_width = width.saturating_sub(20);
                if table && !self.files.is_empty() {
                    lines.push(Line::styled(
                        format!("{:<path_width$}  {:>8}  {:>8}", "FILE", "ADDED", "REMOVED"),
                        muted,
                    ));
                    lines.push(Line::default());
                }
                for file in &self.files {
                    if table {
                        for (index, path) in wrap(&file.path, path_width).into_iter().enumerate() {
                            let padding = path_width.saturating_sub(
                                unicode_width::UnicodeWidthStr::width(path.as_str()),
                            );
                            let mut spans =
                                vec![Span::raw(format!("{path}{}", " ".repeat(padding)))];
                            if index == 0 {
                                match (file.added, file.removed) {
                                    (Some(a), Some(r)) => spans.extend([
                                        Span::styled(
                                            format!("  {:>8}", format!("+{a}")),
                                            Style::default().fg(Color::Green),
                                        ),
                                        Span::styled(
                                            format!("  {:>8}", format!("−{r}")),
                                            Style::default().fg(Color::Red),
                                        ),
                                    ]),
                                    _ => spans.push(Span::styled("    Binary file", muted)),
                                }
                            }
                            lines.push(Line::from(spans));
                        }
                        lines.push(Line::default());
                        continue;
                    }
                    append(
                        &mut lines,
                        &file.path,
                        width,
                        Style::default().add_modifier(Modifier::BOLD),
                    );
                    match (file.added, file.removed) {
                        (Some(a), Some(r)) => lines.push(Line::from(vec![
                            Span::styled(format!("+{a}"), Style::default().fg(Color::Green)),
                            Span::raw("  "),
                            Span::styled(format!("−{r}"), Style::default().fg(Color::Red)),
                        ])),
                        _ => lines.push(Line::styled("Binary file", muted)),
                    }
                    lines.push(Line::default());
                }
            }
            _ => {
                for (label, value) in self.metadata() {
                    let value_style = if label == "Refs" {
                        Style::default().fg(crate::git_render::BRANCH_COLOR)
                    } else if label == "Commit" && width >= 60 {
                        Style::default().fg(Color::Cyan)
                    } else {
                        Style::default()
                    };
                    if width >= 60 {
                        for (index, value) in wrap(&value, width - 14).into_iter().enumerate() {
                            lines.push(Line::from(vec![
                                Span::styled(
                                    format!("{:<14}", if index == 0 { label } else { "" }),
                                    muted,
                                ),
                                Span::styled(value, value_style),
                            ]));
                        }
                        if label == "Parents" || label == "Commit date" {
                            lines.push(Line::default());
                        }
                        continue;
                    }
                    section(&mut lines, &label.to_uppercase());
                    append(&mut lines, &value, width, value_style);
                    lines.push(Line::default());
                }
            }
        }
        lines
    }
}
fn section(lines: &mut Vec<Line<'static>>, text: &str) {
    lines.push(Line::styled(
        text.to_owned(),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ));
}
fn append(lines: &mut Vec<Line<'static>>, text: &str, width: usize, style: Style) {
    lines.extend(
        wrap(text, width)
            .into_iter()
            .map(|text| Line::styled(text, style)),
    );
}

pub struct Dialog {
    pub dialog: ErrorDialog,
    task: Option<JoinHandle<Result<Details, String>>>,
    details: Option<Details>,
    error: Option<String>,
    oid: String,
    tab: usize,
    scrolls: [u16; 3],
    copied_hash: bool,
}
impl Dialog {
    pub fn new(repository: PathBuf, oid: String) -> Self {
        let selected = oid.clone();
        Self {
            dialog: ErrorDialog::information("Commit information", ""),
            task: Some(tokio::spawn(async move {
                details(&repository, &selected).await
            })),
            details: None,
            error: None,
            oid,
            tab: 0,
            scrolls: [0; 3],
            copied_hash: false,
        }
    }
    pub fn retarget(&mut self, repository: PathBuf, oid: String) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        let selected = oid.clone();
        self.task = Some(tokio::spawn(async move {
            details(&repository, &selected).await
        }));
        self.oid = oid;
        self.error = None;
        self.dialog.copy_status = None;
        if self.details.is_none() {
            self.dialog.scroll = 0;
            self.scrolls = [0; 3];
        }
    }

    pub fn selected_tab(&self) -> usize {
        self.tab
    }

    pub(crate) fn select_tab(&mut self, tab: usize) {
        self.scrolls[self.tab] = self.dialog.scroll;
        self.tab = tab;
        self.dialog.scroll = self.scrolls[tab];
    }

    pub fn with_tab(mut self, tab: usize) -> Self {
        self.tab = tab.min(2);
        self
    }

    pub fn ready(&self) -> bool {
        self.task.as_ref().is_some_and(|task| task.is_finished())
            || self
                .dialog
                .copy_task
                .as_ref()
                .is_some_and(|task| task.is_finished())
    }
    pub async fn tick(&mut self) {
        if self.task.as_ref().is_some_and(|task| task.is_finished()) {
            self.dialog.scroll = 0;
            self.scrolls = [0; 3];
            self.details = None;
            match self.task.take().expect("finished commit details").await {
                Ok(Ok(details)) => {
                    self.dialog.set_body(details.report());
                    self.details = Some(details);
                }
                result => {
                    self.error = Some(match result {
                        Ok(Err(error)) => error,
                        Err(error) => error.to_string(),
                        _ => unreachable!(),
                    })
                }
            }
        }
        self.dialog.tick().await;
        if self.dialog.copy_status.as_deref() == Some("Message copied") {
            self.dialog.copy_status = Some(
                if self.copied_hash {
                    "Commit hash copied"
                } else {
                    "Commit details copied"
                }
                .into(),
            );
        }
    }
    pub fn copy_report(&mut self) {
        if self.can_copy_report() {
            self.copied_hash = false;
            self.dialog.start_copy();
            self.dialog.copy_status = Some("Copying commit details…".into());
        }
    }

    fn can_copy_report(&self) -> bool {
        self.details.is_some() && self.task.is_none() && self.dialog.copy_task.is_none()
    }

    pub(crate) fn displayed_oid(&self) -> &str {
        self.details
            .as_ref()
            .map_or(&self.oid, |details| &details.oid)
    }

    fn can_copy_hash(&self) -> bool {
        // While retargeting, the visible details still belong to the previous commit.
        self.dialog.copy_task.is_none() && !(self.task.is_some() && self.details.is_some())
    }

    pub(crate) fn copy_hash(&mut self) {
        if self.can_copy_hash() {
            let oid = self.displayed_oid().to_owned();
            self.copied_hash = true;
            self.dialog.copy_status = Some("Copying commit hash…".into());
            self.dialog.copy_task = Some(tokio::spawn(crate::clipboard::copy(oid)));
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Event {
        if key.kind == KeyEventKind::Release {
            return Event::None;
        }
        let tab = match key.code {
            KeyCode::Char('1') => Some(0),
            KeyCode::Char('2') => Some(1),
            KeyCode::Char('3') => Some(2),
            KeyCode::Left => Some((self.tab + 2) % 3),
            KeyCode::Right => Some((self.tab + 1) % 3),
            _ => None,
        };
        if let Some(tab) = tab {
            self.select_tab(tab);
            return Event::None;
        }
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                let enabled = [self.can_copy_report(), true, self.can_copy_hash()];
                modal::cycle(
                    &mut self.dialog.button_focus,
                    &enabled,
                    key.code == KeyCode::BackTab,
                );
                Event::None
            }
            KeyCode::Enter | KeyCode::Char(' ') if self.dialog.button_focus == HASH_BUTTON => {
                if key.kind == KeyEventKind::Press {
                    self.copy_hash();
                }
                Event::None
            }
            KeyCode::Char('y') => {
                self.copy_hash();
                Event::None
            }
            KeyCode::Enter | KeyCode::Char(' ')
                if self.dialog.button_focus == 0 && !self.can_copy_report() =>
            {
                Event::None
            }
            KeyCode::Char('c') if !self.can_copy_report() => Event::None,
            KeyCode::Char('j') => self.dialog.key(KeyEvent::new(KeyCode::Down, key.modifiers)),
            KeyCode::Char('k') => self.dialog.key(KeyEvent::new(KeyCode::Up, key.modifiers)),
            _ => self.dialog.key(key),
        }
    }
    pub fn draw(&self, frame: &mut Frame<'_>) {
        self.draw_with_hints(frame, &str::to_owned, &mut Default::default());
    }
    pub(crate) fn draw_with_hints(
        &self,
        frame: &mut Frame<'_>,
        hint: &dyn Fn(&str) -> String,
        hits: &mut crate::tui::mouse::HitMap,
    ) {
        if frame.area().width < 36 || frame.area().height < 16 {
            let inner = crate::modal::shell(frame, "Commit", 96, 34);
            frame.render_widget(
                Paragraph::new(hint(
                    "Enlarge terminal to view details.\nEsc close · y copy hash",
                ))
                .wrap(ratatui::widgets::Wrap { trim: false }),
                inner,
            );
            return;
        }
        let inner = crate::modal::shell(frame, "Commit information", 96, 34);
        self.draw_content(
            frame,
            inner,
            false,
            self.dialog.button_focus == HASH_BUTTON,
            hint,
            hits,
        );
    }

    pub fn draw_panel(&self, frame: &mut Frame<'_>, inner: Rect) {
        self.draw_panel_with_hints(frame, inner, false, &str::to_owned, &mut Default::default());
    }
    pub(crate) fn draw_panel_with_hints(
        &self,
        frame: &mut Frame<'_>,
        inner: Rect,
        focused: bool,
        hint: &dyn Fn(&str) -> String,
        hits: &mut crate::tui::mouse::HitMap,
    ) {
        if inner.width < PANEL_MIN_WIDTH || inner.height < PANEL_MIN_HEIGHT {
            draw_placeholder(
                frame,
                inner,
                &hint("Enlarge terminal to view details.\nTab history · y copy hash"),
            );
            return;
        }
        self.draw_content(frame, inner, true, focused, hint, hits);
    }

    fn draw_content(
        &self,
        frame: &mut Frame<'_>,
        inner: Rect,
        embedded: bool,
        hash_focused: bool,
        hint: &dyn Fn(&str) -> String,
        hits: &mut crate::tui::mouse::HitMap,
    ) {
        let width = usize::from(inner.width);
        let subject = self.details.as_ref().map_or(
            if self.error.is_some() {
                "Unable to load commit"
            } else {
                "Loading commit…"
            },
            |d| d.subject(),
        );
        let title = wrap(subject, width);
        let title_height = title.len().min(3) as u16;
        let areas = Layout::vertical([
            Constraint::Length(title_height),
            Constraint::Length(2),
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);
        frame.render_widget(
            Paragraph::new(
                title
                    .into_iter()
                    .take(3)
                    .map(|s| Line::styled(s, Style::default().add_modifier(Modifier::BOLD)))
                    .collect::<Vec<_>>(),
            ),
            areas[0],
        );
        let short_oid: String = self.displayed_oid().chars().take(12).collect();
        let hash_button = Button {
            action: (),
            label: modal::COPY_ICON,
            enabled: self.can_copy_hash(),
            primary: false,
        };
        let hash_span = hash_button.span(hash_focused);
        if hash_button.enabled {
            let area = Rect::new(
                areas[1].x + short_oid.width() as u16 + 2,
                areas[1].y,
                hash_span.width() as u16,
                1,
            );
            if embedded {
                hits.commit_hash(area, self.displayed_oid());
            } else {
                modal::control(area, modal::Control::Button(HASH_BUTTON, modal::COPY_ICON));
            }
        }
        let mut identity = vec![
            Span::styled(short_oid, Style::default().fg(Color::Cyan)),
            Span::raw("  "),
            hash_span,
        ];
        if let Some(details) = &self.details {
            let (a, r) = details.totals();
            identity.extend([
                Span::raw(format!(
                    "  ·  {} {}  ",
                    details.files.len(),
                    if details.files.len() == 1 {
                        "file"
                    } else {
                        "files"
                    }
                )),
                Span::styled(format!("+{a}"), Style::default().fg(Color::Green)),
                Span::raw("  "),
                Span::styled(format!("−{r}"), Style::default().fg(Color::Red)),
            ]);
            let binary = details
                .files
                .iter()
                .filter(|file| file.added.is_none())
                .count();
            if binary > 0 {
                identity.push(Span::styled(
                    format!("  ·  {binary} binary"),
                    Style::default().add_modifier(Modifier::DIM),
                ));
            }
        }
        frame.render_widget(
            Paragraph::new(Line::from(identity)).wrap(ratatui::widgets::Wrap { trim: false }),
            areas[1],
        );
        let labels = ["1 Files", "2 Info", "3 Details"];
        let mut x = areas[2].x;
        for (i, label) in labels.iter().enumerate() {
            let w = label.len() as u16 + 2;
            let rect = Rect::new(x, areas[2].y, w, 1).intersection(areas[2]);
            hits.commit_tab(rect, i);
            x = x.saturating_add(w + 1);
        }
        let tabs = labels
            .iter()
            .enumerate()
            .flat_map(|(i, label)| {
                [
                    Span::styled(
                        format!(" {label} "),
                        if i == self.tab {
                            Style::default()
                                .fg(Color::Rgb(230, 230, 230))
                                .bg(Color::Rgb(48, 65, 67))
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().add_modifier(Modifier::DIM)
                        },
                    ),
                    Span::raw(" "),
                ]
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(Line::from(tabs)), areas[2]);
        let build_lines = |width: usize| {
            if let Some(details) = &self.details {
                details.lines(self.tab, width)
            } else {
                let mut lines = vec![];
                append(
                    &mut lines,
                    self.error
                        .as_deref()
                        .unwrap_or("Reading commit metadata and file changes…"),
                    width,
                    Style::default().fg(if self.error.is_some() {
                        Color::Yellow
                    } else {
                        Color::Gray
                    }),
                );
                if self.error.is_some() {
                    lines.push(Line::default());
                    append(
                        &mut lines,
                        if embedded {
                            "Press r to retry."
                        } else {
                            "Close and press i to try again."
                        },
                        width,
                        Style::default(),
                    );
                }
                lines
            }
        };
        let mut lines = build_lines(width);
        let body = crate::scrollbar::content_area(areas[3], lines.len());
        if body.width < areas[3].width {
            lines = build_lines(usize::from(body.width));
        }
        let total = lines.len();
        let max = total
            .saturating_sub(usize::from(areas[3].height))
            .min(u16::MAX as usize) as u16;
        self.dialog.scroll_limit.set(max);
        let scroll = self.dialog.scroll.min(max);
        frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), body);
        crate::scrollbar::report(areas[3], scroll, max);
        if body.width < areas[3].width {
            crate::scrollbar::draw(
                frame,
                crate::scrollbar::border_track(areas[3], body),
                total,
                usize::from(body.height),
                usize::from(scroll),
            );
        }
        let status = self.dialog.copy_status.clone().unwrap_or_else(|| {
            if max > 0 {
                format!(
                    "{}–{} of {total} lines · ↑/↓ scroll",
                    scroll + 1,
                    (usize::from(scroll) + usize::from(areas[3].height)).min(total)
                )
            } else {
                String::new()
            }
        });
        frame.render_widget(
            Paragraph::new(status).style(Style::default().fg(Color::Cyan)),
            areas[4],
        );
        if !embedded {
            crate::modal::buttons(
                frame,
                areas[5],
                &[
                    crate::modal::Button {
                        action: Event::Copy,
                        label: modal::COPY_ICON,
                        enabled: self.can_copy_report(),
                        primary: false,
                    },
                    crate::modal::Button {
                        action: Event::Close,
                        label: "Close",
                        enabled: true,
                        primary: true,
                    },
                ],
                Some(self.dialog.button_focus),
            );
        }
        let hints = if embedded {
            if hash_focused && width < 42 {
                "Enter hash · c details · Tab history"
            } else if width < 42 {
                "1–3 tabs · c details · y hash"
            } else if hash_focused {
                "Enter copy hash · c details · Tab history"
            } else {
                "1–3 tabs · c details · y hash · Tab history"
            }
        } else if width < 45 {
            "Tab actions · c details · y hash"
        } else if width >= 78 {
            "←/→ tabs · ↑/↓ scroll · Tab actions · Enter select · c details · y hash · Esc"
        } else {
            "Tab actions · c details · y hash · Esc close"
        };
        frame.render_widget(
            Paragraph::new(hint(hints)).style(Style::default().add_modifier(Modifier::DIM)),
            areas[6],
        );
    }
}
pub fn draw_placeholder(frame: &mut Frame<'_>, inner: Rect, text: &str) {
    let message = Paragraph::new(text)
        .wrap(ratatui::widgets::Wrap { trim: false })
        .alignment(ratatui::layout::Alignment::Center);
    let height = message
        .line_count(inner.width.max(1))
        .min(usize::from(inner.height)) as u16;
    let area = Rect::new(
        inner.x,
        inner.y + (inner.height - height) / 2,
        inner.width,
        height,
    );
    frame.render_widget(message, area);
}

impl Drop for Dialog {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}
async fn details(repository: &Path, oid: &str) -> Result<Details, String> {
    if ![40, 64].contains(&oid.len()) || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Invalid commit object ID".into());
    }
    let metadata = crate::git::read(
        repository,
        &[
            "show",
            "-s",
            "--no-show-signature",
            "--format=%H%x00%P%x00%an%x00%ae%x00%at%x00%cn%x00%ce%x00%ct%x00%D%x00%B",
            oid,
            "--",
        ],
    )
    .await?;
    let fields = metadata
        .splitn(10, |b| *b == 0)
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect::<Vec<_>>();
    if fields.len() != 10 {
        return Err("Git returned incomplete commit metadata".into());
    }
    let changes = crate::git::read(
        repository,
        &[
            "show",
            "--format=",
            "--no-show-signature",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--numstat",
            "-z",
            "--root",
            "--diff-merges=first-parent",
            oid,
            "--",
        ],
    )
    .await?;
    let mut files = vec![];
    for record in changes.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let parts = record.splitn(3, |b| *b == b'\t').collect::<Vec<_>>();
        if parts.len() != 3 {
            return Err("Git returned incomplete file changes".into());
        }
        let number = |bytes: &[u8]| -> Result<Option<u64>, String> {
            if bytes == b"-" {
                Ok(None)
            } else {
                String::from_utf8_lossy(bytes)
                    .parse()
                    .map(Some)
                    .map_err(|_| "Git returned invalid change counts".into())
            }
        };
        files.push(FileChange {
            path: String::from_utf8_lossy(parts[2]).into_owned(),
            added: number(parts[0])?,
            removed: number(parts[1])?,
        });
    }
    let date = |s: &str| local_date(s.parse().unwrap_or(0));
    Ok(Details {
        repository: repository.into(),
        oid: fields[0].clone(),
        parents: fields[1].clone(),
        author: format!("{} <{}>", fields[2], fields[3]),
        authored: date(&fields[4]),
        committer: format!("{} <{}>", fields[5], fields[6]),
        committed: date(&fields[7]),
        refs: fields[8].replace(", ", "\n"),
        message: fields[9].trim_end().to_owned(),
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Dialog {
        let details = Details {
            repository: "/home/dev/projects/tracr/.git".into(),
            oid: "abc123def456789012345678901234567890123456".into(),
            parents: "0123456789012345678901234567890123456789".into(),
            author: "Alex Morgan <alex@example.com>".into(),
            authored: "19 Nov 2026, 14:32 AEDT (+1100)".into(),
            committer: "Alex Morgan <alex@example.com>".into(),
            committed: "19 Nov 2026, 14:32 AEDT (+1100)".into(),
            refs: "HEAD -> feature/commit-details\norigin/feature/commit-details".into(),
            message: "Make commit history easier to explore\n\nGive each commit a readable overview, a focused file list, and complete metadata.\n\nKeep keyboard navigation predictable and preserve the reader’s place when switching tabs.".into(),
            files: vec![
                FileChange { path: "src/commit_info.rs".into(), added: Some(142), removed: Some(38) },
                FileChange { path: "docs/界面/very-long-file-name-that-must-remain-readable-on-narrow-terminals.md".into(), added: Some(18), removed: Some(4) },
                FileChange { path: "assets/preview.png".into(), added: None, removed: None },
            ],
        };
        let mut dialog = ErrorDialog::information("Commit information", "");
        dialog.set_body(details.report());
        Dialog {
            dialog,
            task: None,
            oid: details.oid.clone(),
            details: Some(details),
            error: None,
            tab: 0,
            scrolls: [0; 3],
            copied_hash: false,
        }
    }

    #[tokio::test]
    async fn pending_commit_keeps_complete_preview_until_latest_result_is_ready() {
        use crossterm::event::KeyModifiers;
        use ratatui::{Terminal, backend::TestBackend};
        fn request(
            info: &mut Dialog,
            oid: &str,
        ) -> tokio::sync::oneshot::Sender<Result<Details, String>> {
            info.retarget("/unused".into(), oid.into());
            info.task.take().unwrap().abort();
            let (tx, rx) = tokio::sync::oneshot::channel();
            info.task = Some(tokio::spawn(async move { rx.await.unwrap() }));
            tx
        }
        fn render(info: &Dialog, width: u16) -> String {
            let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
            terminal
                .draw(|frame| info.draw_panel(frame, frame.area()))
                .unwrap();
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect()
        }
        let mut info = example();
        info.tab = 1;
        info.dialog.scroll = 2;
        let original = render(&info, 80);
        let first = request(&mut info, "1111111111111111111111111111111111111111");
        assert_eq!(render(&info, 80), original);
        assert!(!render(&info, 44).contains("Loading commit"));
        info.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        info.copy_report();
        assert!(info.dialog.copy_task.is_none());
        let mut superseded = example().details.take().unwrap();
        superseded.message = "Superseded commit".into();
        first
            .send(Ok(superseded))
            .unwrap_or_else(|_| panic!("first request closed"));
        let latest = request(&mut info, "2222222222222222222222222222222222222222");
        tokio::task::yield_now().await;
        info.tick().await;
        assert_eq!(render(&info, 80), original);
        let mut details = example().details.take().unwrap();
        details.oid = "2222222222222222222222222222222222222222".into();
        details.message = "Newest commit".into();
        latest
            .send(Ok(details))
            .unwrap_or_else(|_| panic!("latest request closed"));
        while !info.ready() {
            tokio::task::yield_now().await;
        }
        info.tick().await;
        let screen = render(&info, 80);
        assert!(screen.contains("Newest commit"));
        assert!(screen.contains("222222222222"));
        assert!(!screen.contains("Superseded commit"));
        assert_eq!(info.selected_tab(), 1);
        assert_eq!(info.dialog.scroll, 0);
        let failure = request(&mut info, "3333333333333333333333333333333333333333");
        assert!(render(&info, 80).contains("Newest commit"));
        failure
            .send(Err("Commit unavailable".into()))
            .unwrap_or_else(|_| panic!("request closed"));
        while !info.ready() {
            tokio::task::yield_now().await;
        }
        info.tick().await;
        let screen = render(&info, 80);
        assert!(screen.contains("Unable to load commit"));
        assert!(screen.contains("Commit unavailable"));
        assert!(!screen.contains("Newest commit"));
    }

    #[test]
    fn embedded_details_stay_inside_their_panel() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut info = example();
        for (width, height) in [(160, 40), (100, 24), (70, 18), (20, 8), (2, 1)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let area = Rect::new(width / 2, 0, width - width / 2, height);
            for tab in 0..3 {
                info.tab = tab;
                terminal.draw(|frame| info.draw_panel(frame, area)).unwrap();
                let buffer = terminal.backend().buffer();
                for y in 0..height {
                    for x in 0..width / 2 {
                        assert_eq!(buffer[(x, y)].symbol(), " ");
                    }
                }
                let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
                assert!(!text.contains("Tab actions"));
                if area.width >= 45 && area.height >= 14 {
                    assert!(text.contains("Tab history"));
                    assert!(text.contains("1 Files") && text.contains("2 Info"));
                }
            }
        }
    }

    #[test]
    fn responsive_tabs_keep_controls_visible_and_restore_scroll() {
        use crossterm::event::KeyModifiers;
        use ratatui::{Terminal, backend::TestBackend};
        let mut info = example();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for (width, height) in [(120, 40), (80, 24), (40, 18), (36, 16), (20, 8), (1, 1)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for (shortcut, label, content) in [
                ('1', "1 Files", "src/commit_info.rs"),
                ('2', "2 Info", "MESSAGE"),
                ('3', "3 Details", "abc123def456789"),
            ] {
                info.key(key(KeyCode::Char(shortcut)));
                terminal.draw(|frame| info.draw(frame)).unwrap();
                let buffer = terminal.backend().buffer();
                let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
                if width >= 36 && height >= 16 {
                    assert!(
                        text.contains("1 Files")
                            && text.contains("2 Info")
                            && text.contains("3 Details"),
                        "{width}x{height}: {text}"
                    );
                    assert!(text.contains(content), "{width}x{height}: {text}");
                    assert!(text.contains("Close") && text.contains("y hash"), "{text}");
                    let selected: String = buffer
                        .content
                        .iter()
                        .filter(|cell| cell.bg == Color::Rgb(48, 65, 67))
                        .map(|cell| {
                            assert_eq!(cell.fg, Color::Rgb(230, 230, 230));
                            assert!(cell.modifier.contains(Modifier::BOLD));
                            cell.symbol()
                        })
                        .collect();
                    assert!(
                        selected.trim().starts_with(label),
                        "{width}x{height}: selected tab {selected:?}"
                    );
                }
            }
        }
        info.tab = 2;
        info.dialog.scroll_limit.set(100);
        info.key(key(KeyCode::PageDown));
        assert_eq!(info.dialog.scroll, 10);
        info.key(key(KeyCode::Char('1')));
        assert_eq!(info.dialog.scroll, 0);
        info.key(key(KeyCode::Left));
        assert_eq!(info.tab, 2);
        assert_eq!(info.dialog.scroll, 10);
        assert!(matches!(info.key(key(KeyCode::Char('c'))), Event::Copy));
        assert!(info.dialog.report().contains("assets/preview.png  Binary"));
        assert!(matches!(info.key(key(KeyCode::Esc)), Event::Close));
    }

    #[test]
    fn loading_and_error_states_keep_close_available_without_copying_partial_details() {
        use crossterm::event::KeyModifiers;
        let mut info = example();
        info.details = None;
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(matches!(info.key(key(KeyCode::Char('c'))), Event::None));
        assert!(matches!(info.key(key(KeyCode::Enter)), Event::Close));
        info.key(key(KeyCode::Tab));
        assert_eq!(info.dialog.button_focus, HASH_BUTTON);
        info.key(key(KeyCode::Tab));
        assert_eq!(info.dialog.button_focus, 1);
        assert!(matches!(info.key(key(KeyCode::Enter)), Event::Close));
        info.error = Some("Commit object is no longer available".into());
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| info.draw(frame)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("Unable to load commit"));
        assert!(text.contains("Close and press i to try again."));
    }

    fn git(path: &std::path::Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(path)
            .args([
                "-c",
                "user.name=Commit Tester",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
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
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    #[tokio::test]
    async fn details_read_selected_commit_instead_of_head_and_include_full_message() {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-qb", "main"]);
        std::fs::write(repo.path().join("example.txt"), "one\n").unwrap();
        std::fs::write(repo.path().join("tab\tname.txt"), "other\n").unwrap();
        std::fs::write(repo.path().join("binary.dat"), b"\0\x01\x02").unwrap();
        git(repo.path(), &["add", "."]);
        git(
            repo.path(),
            &[
                "commit",
                "-qm",
                "First subject\n\nFull body with Unicode: café\nAnother paragraph.",
            ],
        );
        let oid = git(repo.path(), &["rev-parse", "HEAD"]);
        git(
            repo.path(),
            &["commit", "--allow-empty", "-qm", "Later commit"],
        );
        let head = git(repo.path(), &["rev-parse", "HEAD"]);
        let body = details(&repo.path().join(".git"), &oid)
            .await
            .unwrap()
            .report();
        assert!(body.contains("tab\tname.txt  +1 -0"));
        assert!(body.contains("binary.dat  Binary"));
        for expected in [
            &oid,
            "Parents:",
            "Author: Commit Tester <test@example.invalid>",
            "Author date:",
            "Committer:",
            "Commit date:",
            "First subject",
            "Full body with Unicode: café",
            "Another paragraph.",
            "example.txt",
            "+1 -0",
        ] {
            assert!(body.contains(expected), "missing {expected}: {body}");
        }
        assert!(!body.contains("Later commit"));
        assert!(
            details(repo.path(), &head)
                .await
                .unwrap()
                .report()
                .contains(&format!("Parents: {oid}"))
        );
        assert!(details(repo.path(), "--all").await.is_err());
        assert!(details(repo.path(), &"0".repeat(40)).await.is_err());
    }
}
