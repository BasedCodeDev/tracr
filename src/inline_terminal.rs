//! Terminal views and PTY management. Output is parsed before rendering.
use crate::{
    browser::Browser,
    domain::{LaunchCommand, RuntimeStatus, SessionKey},
    terminal_host::{self as host, Reply, Request},
};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use portable_pty::{CommandBuilder, MasterPty, PtySize};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::Span,
    widgets::{Borders, Paragraph},
};
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::{
    io::{self, Read, Write},
    sync::mpsc,
    time::{Duration, Instant},
};

pub(crate) mod kitty;
mod shared;
pub(crate) mod titles;
use shared::host_size;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[cfg(unix)]
fn io_ready(fd: std::os::fd::RawFd, events: i16) -> bool {
    let mut descriptor = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    // SAFETY: fd is owned by the worker and descriptor is a valid single entry.
    unsafe { libc::poll(&mut descriptor, 1, 100) > 0 }
}

/// Presentation data resolved from cached discovery, never from Git during drawing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorktreeLabel {
    name: String,
    dirty: bool,
}
impl WorktreeLabel {
    pub(crate) fn for_folder(
        browser: &crate::browser::Browser,
        folder: &std::path::Path,
    ) -> Option<Self> {
        let crate::git_discovery::Outcome::Repository {
            repository,
            root: Some(root),
        } = browser.ownership.get(folder)?.effective()?
        else {
            return None;
        };
        let worktree = browser
            .repositories
            .get(&repository.common_dir)?
            .worktrees
            .iter()
            .skip(1)
            .find(|w| !w.bare && &w.path == root)?;
        let name = worktree
            .branch
            .as_deref()
            .map(|b| b.strip_prefix("refs/heads/").unwrap_or(b))
            .map(str::to_owned)
            .unwrap_or_else(|| {
                root.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            });
        Some(Self {
            name: crate::browser::safe_text(&name),
            dirty: browser
                .worktree_status
                .get(root)
                .and_then(|s| s.as_ref().ok())
                .is_some_and(|s| s.dirty()),
        })
    }

    fn line(&self, width: u16) -> ratatui::text::Line<'static> {
        use ratatui::text::{Line, Span};
        use unicode_segmentation::UnicodeSegmentation;
        use unicode_width::UnicodeWidthStr;
        let suffix = if self.dirty { " *" } else { "" };
        let available = usize::from(width).saturating_sub(suffix.len());
        let mut name = String::new();
        let clipped = self.name.width() > available;
        let budget = available.saturating_sub(usize::from(clipped));
        for grapheme in self.name.graphemes(true) {
            if name.width() + grapheme.width() > budget {
                break;
            }
            name.push_str(grapheme);
        }
        if clipped && available > 0 {
            name.push('…');
        }
        Line::from(vec![
            Span::styled(name, Style::default().fg(crate::git_render::BRANCH_COLOR)),
            Span::styled(
                if self.dirty && width == 1 {
                    "*"
                } else if width == 0 {
                    ""
                } else {
                    suffix
                },
                Style::default().fg(crate::git_render::DIRTY_COLOR),
            ),
        ])
    }
}

#[derive(PartialEq)]
enum Ownership {
    Owned,
    Preview,
}

struct Pty {
    #[cfg(windows)]
    _job: crate::platform::ChildJob,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    writer: mpsc::SyncSender<Vec<u8>>,
    pending_input: std::cell::RefCell<std::collections::VecDeque<Vec<u8>>>,
    queued_bytes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    writer_status: mpsc::Receiver<String>,
    output: mpsc::Receiver<(Option<u64>, Vec<u8>)>,
    io_stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    output_closed: bool,
    delivery_failed: bool,
    exit: Option<Instant>,
    title_source: Option<titles::Source>,
}

struct Remote {
    group_pid: Option<u32>,
    client: host::Shared,
    control: Option<u64>,
    cursor: Option<host::ViewCursor>,
    backlogged: bool,
    // A reader's absolute top row. None follows the live edge.
    viewport_top: Option<u64>,
    suppress_enter_tail: bool,
    supports_prepared_draft: bool,
    spectating: bool,
}

pub(crate) struct Session {
    ownership: Ownership,
    pub(crate) id: u64,
    pub(crate) key: Option<SessionKey>,
    pub(crate) codex_activity: Option<RuntimeStatus>,
    pub(crate) codex_started_at: Option<u64>,
    pub(crate) codex_waiting: Option<host::HostedWaiting>,
    waiting_sequence: u64,
    pub(crate) title: String,
    title_thread: Option<titles::Thread>,
    observed_threads: Vec<titles::Thread>,
    conversation_revision: u64,
    history_visit: Option<(u64, Option<SessionKey>)>,
    tracks_title: bool,
    switched_conversation: bool,
    pub(crate) folder: std::path::PathBuf,
    modes: crate::terminal_input::Modes,
    focused: Option<bool>,
    selection: Option<crate::terminal_selection::Selection>,
    click: Option<(Instant, crate::terminal_selection::Point, u8)>,
    // Release the child press even when its pane disappears mid-gesture.
    pending_mouse_release: Option<Vec<u8>>,
    parser: vt100::Parser,
    queries: vte::Parser,
    graphics: kitty::Graphics,
    alternate_scroll: bool,
    pid: Option<u32>,
    size: (u16, u16),
    stopping: Option<Instant>,
    pty: Option<Pty>,
    remote: Option<Remote>,
    preview_owner: Option<u64>,
    controller: Option<(u64, u64)>,
    revision: u64,
    reset: u64,
}
#[cfg(unix)]
fn signal_process_group(pid: Option<u32>, signal: i32) {
    if let Some(pid) = pid {
        // SAFETY: portable-pty starts the owned child in a new process group.
        unsafe {
            libc::kill(-(pid as i32), signal);
        }
    }
}

impl Session {
    pub(crate) fn is_closing(&self) -> bool {
        self.stopping.is_some()
    }

    pub(crate) fn resume_key(&self) -> Option<&SessionKey> {
        self.key.as_ref().filter(|_| !self.switched_conversation)
    }

    fn matches_conversation(&self, key: &SessionKey) -> bool {
        self.title_thread.as_ref().map_or_else(
            || self.resume_key() == Some(key),
            |thread| thread.matches_key(key),
        )
    }

    fn has_legacy_codex_label(&self) -> bool {
        self.key.is_none()
            && !self.tracks_title
            && self.title_thread.is_none()
            && !self.switched_conversation
            && (self.title == titles::untitled(&self.folder)
                || self
                    .title
                    .strip_prefix("New session · ")
                    .is_some_and(|path| path == self.folder.to_string_lossy()))
    }

    fn status_span(&self, runtime: RuntimeStatus) -> Span<'static> {
        if self.stopping.is_some() {
            return Span::styled("closing", Style::default().fg(Color::DarkGray));
        }
        let label = match runtime {
            RuntimeStatus::Idle => "idle",
            RuntimeStatus::Running => "working",
            RuntimeStatus::Waiting { .. } => "waiting",
            RuntimeStatus::Error => "error",
            RuntimeStatus::Unknown | RuntimeStatus::Unloaded => "open",
        };
        let color = if runtime == RuntimeStatus::Error {
            Color::Red
        } else {
            crate::tui::activity_color(runtime).unwrap_or(Color::Reset)
        };
        Span::styled(label, Style::default().fg(color))
    }

    #[cfg(unix)]
    fn signal(&self, signal: i32) {
        signal_process_group(self.pid, signal);
    }
    fn stop(&mut self) {
        if self.stopping.is_none() {
            #[cfg(unix)]
            self.signal(libc::SIGTERM);
            #[cfg(unix)]
            self.signal(libc::SIGCONT);
            #[cfg(windows)]
            if let Some(pty) = &mut self.pty {
                let _ = pty.child.kill();
            }
            self.stopping = Some(Instant::now());
        }
    }
    fn write(&self, bytes: Vec<u8>) -> io::Result<()> {
        if let Some(remote) = &self.remote {
            if let Some(control) = remote.control {
                remote
                    .client
                    .borrow_mut()
                    .ok(Request::Input(self.id, control, bytes))?;
            }
            return Ok(());
        }
        self.pty.as_ref().expect("local PTY").write(bytes)
    }

    fn paste_prepared_draft(&self, text: &str) -> io::Result<bool> {
        if self.conversation_revision > 1 {
            return Err(io::Error::other(
                "This terminal now displays a different session",
            ));
        }
        if self.is_closing()
            || !self.parser.screen().bracketed_paste()
            || text.trim().is_empty()
            || text.chars().any(char::is_control)
        {
            return Ok(false);
        }
        self.write(encode_bracketed_paste(text))?;
        Ok(true)
    }

    pub(crate) fn writable(&self) -> bool {
        self.remote
            .as_ref()
            .is_none_or(|remote| remote.control.is_some())
    }

    fn reader_view(&self, height: u16) -> Option<(u64, u64)> {
        let remote = self
            .remote
            .as_ref()
            .filter(|remote| remote.control.is_none())?;
        let screen = self.parser.screen();
        let live_top = screen
            .history_end()
            .saturating_sub(u64::from(height))
            .max(screen.history_cursor());
        let top = remote.viewport_top.unwrap_or(live_top);
        Some((top.clamp(screen.history_start(), live_top), live_top))
    }

    fn scroll_view(&mut self, height: u16, rows: i16) {
        if let Some((top, live_top)) = self.reader_view(height) {
            let top = top
                .saturating_add_signed(i64::from(rows))
                .clamp(self.parser.screen().history_start(), live_top);
            self.remote.as_mut().unwrap().viewport_top = (top < live_top).then_some(top);
        } else {
            let offset = self.parser.screen().scrollback();
            self.parser
                .set_scrollback(offset.saturating_add_signed(-isize::from(rows)));
        }
    }

    fn view_point(&self, height: u16, row: u16, col: u16) -> crate::terminal_selection::Point {
        let screen = self.parser.screen();
        if let Some((top, _)) = self.reader_view(height) {
            crate::terminal_selection::Point(
                (top + u64::from(row)).min(screen.history_end().saturating_sub(1)),
                col.min(screen.size().1.saturating_sub(1)),
            )
        } else {
            crate::terminal_selection::Point(screen.viewport_start() + u64::from(row), col)
        }
    }

    fn resize(&mut self, size: (u16, u16)) -> io::Result<()> {
        if let Some(remote) = &self.remote {
            if let Some(control) = remote.control {
                remote
                    .client
                    .borrow_mut()
                    .ok(Request::Resize(self.id, control, size))?;
            }
        } else {
            self.pty
                .as_ref()
                .expect("local PTY")
                .master
                .resize(PtySize {
                    rows: size.0,
                    cols: size.1,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(io::Error::other)?;
            self.parser.set_size(size.0, size.1);
            self.revision += 1;
        }
        self.selection = None;
        self.size = size;
        Ok(())
    }

    fn focus_child(&mut self, focus: bool) -> io::Result<()> {
        if self.modes.focus {
            if self.focused != Some(focus) {
                self.write(if focus { b"\x1b[I" } else { b"\x1b[O" }.to_vec())?;
            }
            self.focused = Some(focus);
        } else {
            self.focused = None;
        }
        Ok(())
    }
}

impl Pty {
    fn write(&self, bytes: Vec<u8>) -> io::Result<()> {
        self.queued_bytes
            .fetch_add(bytes.len(), std::sync::atomic::Ordering::Relaxed);
        self.pending_input.borrow_mut().push_back(bytes);
        self.flush_input()
    }

    fn flush_input(&self) -> io::Result<()> {
        let mut pending = self.pending_input.borrow_mut();
        while let Some(bytes) = pending.pop_front() {
            match self.writer.try_send(bytes) {
                Ok(()) => (),
                Err(mpsc::TrySendError::Full(bytes)) => {
                    pending.push_front(bytes);
                    break;
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Err(io::Error::other("Terminal input writer disconnected"));
                }
            }
        }
        Ok(())
    }

    fn backlogged(&self) -> bool {
        !self.delivery_failed
            && self.queued_bytes.load(std::sync::atomic::Ordering::Relaxed) > 4 * 1024 * 1024
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(pty) = &mut self.pty {
            #[cfg(unix)]
            signal_process_group(self.pid, libc::SIGKILL);
            pty.io_stop
                .store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = pty.child.kill();
            let _ = pty.child.wait();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionLocation {
    Here,
    Elsewhere,
    Unmarked,
}

#[derive(Default)]
pub struct Manager {
    sessions: Vec<Session>,
    folder_views: std::collections::BTreeMap<std::path::PathBuf, u64>,
    next_id: u64,
    pub active: Option<u64>,
    last_controlled: Option<u64>,
    history_sequence: u64,
    pub area: Rect,
    pub visible: bool,
    pub copy_request: Option<String>,
    pub input_error: Option<String>,
    remote: Option<host::Shared>,
    known: std::collections::BTreeSet<u64>,
    focus_elsewhere: std::collections::BTreeSet<u64>,
    pub(crate) remote_reviews: std::collections::BTreeSet<SessionKey>,
    pub(crate) review_registry: host::ReviewRegistry,
    pub(crate) local_review: Option<host::ActiveReview>,
    preview: bool,
    last_poll: Option<Instant>,
    pub(crate) background: bool,
    last_destination_lookup: Option<Instant>,
    last_polled_active: Option<u64>,
    swap_epoch: u64,
    published_view: Option<(host::ViewDisplay, u64)>,
    incoming_swap: Option<Box<host::SwappedView>>,
    incoming_workspace: Option<Box<host::WorkspaceHandoff>>,
    pub(crate) output_wake: Option<host::OutputWake>,
    exit_cursor: u64,
    titles: titles::Controller,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct DiscardTerminal {
    #[serde(default)]
    pub(crate) group_pid: Option<u32>,
    pub(crate) id: u64,
    pub(crate) title: String,
    #[serde(with = "host::path_codec")]
    pub(crate) folder: std::path::PathBuf,
    pub(crate) key: Option<SessionKey>,
    pub(crate) owned: bool,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub struct ExitNotice {
    pub(crate) preview_owner: Option<u64>,
    pub(crate) id: u64,
    pub(crate) exit_verified: bool,
    pub message: String,
    pub failed: bool,
    pub was_active: bool,
}
fn encode_bracketed_paste(text: &str) -> Vec<u8> {
    format!("\x1b[200~{text}\x1b[201~").into_bytes()
}

pub enum Input {
    Pass,
    Consumed,
    Reattached,
}

// CLOCK_MONOTONIC is shared by the UI and the terminal host.
#[cfg(unix)]
pub(crate) fn monotonic_ns() -> Option<u64> {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime initializes the timespec on success.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, time.as_mut_ptr()) } != 0 {
        return None;
    }
    let time = unsafe { time.assume_init() };
    Some(u64::try_from(time.tv_sec).ok()? * 1_000_000_000 + u64::try_from(time.tv_nsec).ok()?)
}
#[cfg(windows)]
pub(crate) fn monotonic_ns() -> Option<u64> {
    Some(unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() } * 1_000_000)
}
fn tick_selection(s: &mut Session, visible: bool, height: u16) -> bool {
    if let Some(selection) = s.selection.as_ref().filter(|selection| {
        selection.dragging
            && selection.edge != 0
            && visible
            && selection.tick.elapsed() >= Duration::from_millis(60)
    }) {
        let edge = selection.edge;
        let col = selection.head.1;
        s.scroll_view(height, i16::from(edge));
        let bottom = if s.writable() { s.size.0 } else { height };
        let row = if edge < 0 {
            0
        } else {
            bottom.saturating_sub(1)
        };
        let point = s.view_point(height, row, col);
        let selection = s.selection.as_mut().unwrap();
        selection.update(s.parser.screen(), point);
        selection.tick = Instant::now();
        return true;
    }
    false
}

impl Manager {
    pub(crate) fn conversation_key<'a>(&'a self, session: &'a Session) -> Option<&'a SessionKey> {
        match &session.title_thread {
            Some(thread) => thread
                .exact_key()
                .or_else(|| self.titles.context(thread).map(|context| &context.key))
                .or_else(|| session.resume_key().filter(|key| thread.matches_key(key))),
            None => session.resume_key(),
        }
    }

    // The displayed terminal can be a preview or spectator. Only a successful
    // change of control commits a visit. Storing it on the view's own Session
    // makes it expire automatically when the terminal leaves the catalog.
    fn record_control(&mut self, next: Option<u64>) {
        if next == self.last_controlled {
            return;
        }
        if let Some(previous) = self.last_controlled
            && let Some(index) = self.sessions.iter().position(|s| s.id == previous)
        {
            self.history_sequence += 1;
            let key = self.conversation_key(&self.sessions[index]).cloned();
            self.sessions[index].history_visit = Some((self.history_sequence, key));
        }
        self.last_controlled = next;
    }

    pub(crate) fn session_history(&self) -> Vec<SessionKey> {
        let mut seen = std::collections::BTreeSet::new();
        let mut current = None;
        let mut visits = Vec::new();
        for session in &self.sessions {
            if session.ownership != Ownership::Owned || session.is_closing() {
                continue;
            }
            let Some(key) = self.conversation_key(session) else {
                continue;
            };
            if Some(session.id) == self.last_controlled {
                seen.insert(key);
                if self.terminal_location(session.id) == SessionLocation::Here {
                    current = Some(key);
                }
            } else if let Some((order, previous)) = &session.history_visit
                // A new conversation may only acquire its identity after the
                // switch. Never substitute a different known conversation.
                && previous.as_ref().is_none_or(|saved| saved == key)
            {
                visits.push((*order, key));
            }
        }
        visits.sort_unstable_by_key(|(order, _)| std::cmp::Reverse(*order));
        let previous = visits
            .into_iter()
            .map(|(_, key)| key)
            .filter(|key| seen.insert(*key));
        current.into_iter().chain(previous).cloned().collect()
    }

    pub(crate) fn hosted_sessions(
        &self,
        browser: &crate::browser::Browser,
    ) -> std::collections::BTreeMap<SessionKey, crate::browser::HostedSession> {
        self.sessions
            .iter()
            .filter(|session| session.ownership == Ownership::Owned)
            .filter_map(|session| {
                Some((
                    self.conversation_key(session)?.clone(),
                    crate::browser::HostedSession {
                        folder: session.folder.clone(),
                        title: self.display_title(session, browser),
                        status: session.codex_activity,
                    },
                ))
            })
            .collect()
    }

    pub(crate) fn displayed_terminal(&self) -> Option<u64> {
        self.active.filter(|_| self.visible)
    }

    pub(crate) fn terminal_location(&self, id: u64) -> SessionLocation {
        if self.displayed_terminal() == Some(id)
            && self
                .sessions
                .iter()
                .any(|s| s.id == id && s.writable() && !s.is_closing())
        {
            SessionLocation::Here
        } else if self.focus_elsewhere.contains(&id) {
            SessionLocation::Elsewhere
        } else {
            SessionLocation::Unmarked
        }
    }

    pub(crate) fn session_location(&self, key: &SessionKey) -> SessionLocation {
        if self.displayed_terminal().is_none() && self.focus_elsewhere.is_empty() {
            return SessionLocation::Unmarked;
        }
        self.hosted_session_id(key)
            .map_or(SessionLocation::Unmarked, |id| self.terminal_location(id))
    }

    pub(crate) fn hosted_session_id(&self, key: &SessionKey) -> Option<u64> {
        self.sessions
            .iter()
            .filter(|session| session.ownership == Ownership::Owned)
            .filter(|session| self.conversation_key(session) == Some(key))
            .min_by_key(|session| {
                (
                    session.is_closing(),
                    self.active != Some(session.id),
                    session.id,
                )
            })
            .map(|session| session.id)
    }

    pub(crate) fn context_key<'a>(
        &'a self,
        session: &'a Session,
        browser: &'a Browser,
    ) -> Option<&'a SessionKey> {
        if let Some(key) = self.conversation_key(session) {
            return Some(key);
        }
        // Older hosts give new Codex terminals a folder label but lack ID tracking.
        if !session.has_legacy_codex_label() || session.is_closing() {
            return None;
        }
        let key = browser.sole_live_context_key(&session.folder)?;
        let ambiguous = self.open_terminals().any(|other| {
            other.id != session.id
                && (other.folder == session.folder || self.conversation_key(other) == Some(key))
        });
        (!ambiguous).then_some(key)
    }

    // Keep the PTY launch folder intact for host ownership and process cleanup.
    pub(crate) fn context_folder<'a>(
        &'a self,
        session: &'a Session,
        browser: &'a Browser,
    ) -> &'a std::path::Path {
        self.context_key(session, browser)
            .and_then(|key| browser.terminal_session_folder(key))
            .unwrap_or(&session.folder)
    }

    pub(crate) fn active_context_folder<'a>(
        &'a self,
        browser: &'a Browser,
    ) -> Option<&'a std::path::Path> {
        let id = self.active?;
        let session = self.open_terminals().find(|session| session.id == id)?;
        Some(self.context_folder(session, browser))
    }

    pub(crate) fn unidentified_codex_terminals<'a>(
        &'a self,
        browser: &'a Browser,
    ) -> impl Iterator<Item = &'a Session> {
        self.open_terminals().filter(|terminal| {
            !terminal.is_closing()
                && terminal.has_legacy_codex_label()
                && self.context_key(terminal, browser).is_none()
        })
    }

    pub(crate) fn display_status(
        &self,
        session: &Session,
        browser: &crate::browser::Browser,
        animation: &crate::activity_animation::ActivityAnimation,
    ) -> Span<'static> {
        let status = self.conversation_display_status(session, browser);
        let mut span = session.status_span(status.runtime);
        if status.reviewing && !session.is_closing() {
            span.content = "Reviewing".into();
            span.style.fg = Some(crate::activity_animation::REVIEWING);
        } else if status.finished {
            span.content = "Finished".into();
            span.style.fg = Some(animation.finished_color());
        }
        span.content = animation.status_label(status, &span.content).into();
        span
    }

    pub(crate) fn conversation_display_status(
        &self,
        session: &Session,
        browser: &Browser,
    ) -> crate::domain::DisplayStatus {
        let runtime = if session.is_closing() {
            RuntimeStatus::Unknown
        } else {
            self.conversation_status(session, browser)
        };
        self.context_key(session, browser).map_or(
            crate::domain::DisplayStatus {
                runtime,
                finished: false,
                reviewing: false,
            },
            |key| browser.display_status(key, runtime),
        )
    }

    pub(crate) fn conversation_status(
        &self,
        session: &Session,
        browser: &crate::browser::Browser,
    ) -> RuntimeStatus {
        self.context_key(session, browser).map_or_else(
            || {
                if session.title_thread.is_none() && !session.switched_conversation {
                    session.codex_activity.unwrap_or_default()
                } else {
                    RuntimeStatus::Unknown
                }
            },
            |key| browser.runtime_status(key),
        )
    }

    pub(crate) fn display_title(
        &self,
        session: &Session,
        browser: &crate::browser::Browser,
    ) -> String {
        use crate::browser::safe_text;
        let key = self.context_key(session, browser);
        if let Some(key) = key {
            let title = browser
                .live_context_title(key)
                .or_else(|| {
                    session
                        .title_thread
                        .as_ref()
                        .and_then(|thread| self.titles.context(thread))
                        .and_then(|context| context.title.as_deref())
                })
                .or_else(|| browser.inventory_context_title(key))
                .or_else(|| (Some(key) == session.key.as_ref()).then_some(session.title.as_str()));
            if let Some(title) = title {
                return safe_text(title);
            }
        }
        if session.switched_conversation || session.title_thread.is_some() {
            return safe_text(&titles::untitled(&session.folder));
        }
        if session.has_legacy_codex_label() {
            return safe_text(&titles::untitled(&session.folder));
        }
        safe_text(&session.title)
    }

    pub(crate) async fn tick_titles(&mut self, browser: &crate::browser::Browser) -> bool {
        let threads = self
            .sessions
            .iter()
            .filter(|session| session.ownership == Ownership::Owned)
            .filter_map(|session| session.title_thread.as_ref());
        self.titles.tick(browser, threads).await
    }

    /// Return the displayed folder to its session list without stopping its process.
    pub fn background(&mut self) {
        self.record_control(None);
        if let Some(folder) = self.active_folder() {
            self.folder_views.remove(&folder);
        }
        self.active = None;
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    pub(crate) fn open_terminals(&self) -> impl Iterator<Item = &Session> {
        self.sessions.iter()
    }

    pub(crate) fn worktree_terminals(&self, root: &std::path::Path) -> Vec<DiscardTerminal> {
        self.discard_terminals(|session| {
            session.folder.starts_with(root)
                || std::fs::canonicalize(&session.folder).is_ok_and(|path| path.starts_with(root))
        })
    }

    pub(crate) fn stop_terminals(
        &self,
    ) -> Vec<(SessionKey, Vec<DiscardTerminal>, Vec<titles::Thread>)> {
        self.open_terminals()
            .filter_map(|terminal| {
                let key = self.conversation_key(terminal)?.clone();
                let terminals = self.discard_terminals(|other| other.id == terminal.id);
                Some((key, terminals, terminal.observed_threads.clone()))
            })
            .collect()
    }

    pub(crate) fn session_terminals(&self, key: &SessionKey) -> Vec<DiscardTerminal> {
        self.discard_terminals(|session| self.conversation_key(session) == Some(key))
    }

    fn discard_terminals(&self, matches: impl Fn(&Session) -> bool) -> Vec<DiscardTerminal> {
        self.sessions
            .iter()
            .filter(|session| matches(session))
            .map(|session| DiscardTerminal {
                group_pid: session.pid.or_else(|| session.remote.as_ref()?.group_pid),
                id: session.id,
                title: session.title.clone(),
                folder: session.folder.clone(),
                key: session.key.clone(),
                owned: session.ownership == Ownership::Owned,
            })
            .collect()
    }

    pub(crate) fn close_worktree_terminals(
        &mut self,
        root: &std::path::Path,
        reviewed: &[DiscardTerminal],
    ) -> std::result::Result<Vec<DiscardTerminal>, Vec<DiscardTerminal>> {
        if let Some(result) = self.close_remote(host::Target::worktree(root), reviewed) {
            return result;
        }
        self.close_discard_terminals(self.worktree_terminals(root), reviewed)
    }

    pub(crate) fn close_session_terminals(
        &mut self,
        key: &SessionKey,
        reviewed: &[DiscardTerminal],
    ) -> std::result::Result<Vec<DiscardTerminal>, Vec<DiscardTerminal>> {
        if let Some(result) = self.close_remote(host::Target::Session(key.clone()), reviewed) {
            return result;
        }
        self.close_discard_terminals(self.session_terminals(key), reviewed)
    }

    fn close_discard_terminals(
        &mut self,
        mut current: Vec<DiscardTerminal>,
        reviewed: &[DiscardTerminal],
    ) -> std::result::Result<Vec<DiscardTerminal>, Vec<DiscardTerminal>> {
        if current.iter().any(|terminal| !reviewed.contains(terminal)) {
            return Err(current);
        }
        current.retain(|terminal| terminal.owned);
        for terminal in &current {
            if let Some(session) = self
                .sessions
                .iter_mut()
                .find(|session| session.id == terminal.id)
            {
                session.stop();
            }
        }
        Ok(current)
    }

    pub fn owns(&self, key: &SessionKey) -> bool {
        self.hosted_session_id(key).is_some()
            || self.sessions.iter().any(|session| {
                session.ownership == Ownership::Preview
                    && self.is_known(session.id)
                    && session.resume_key() == Some(key)
            })
    }
    /// Restore a folder's view without moving keyboard focus or restarting its PTY.
    pub fn sync_folder(&mut self, folder: Option<&std::path::Path>) {
        self.sync_preview(folder, None);
    }
    /// Temporarily display an owned session without changing any folder's saved view.
    pub fn sync_preview(&mut self, folder: Option<&std::path::Path>, key: Option<&SessionKey>) {
        self.active = key
            .and_then(|key| self.hosted_session_id(key))
            .or_else(|| folder.and_then(|path| self.folder_views.get(path)).copied());
    }
    /// Hide and stop disposable clients without touching a daemon or another manager.
    pub(crate) fn stop_preview(&mut self) {
        self.active = None;
        self.visible = false;
        self.folder_views.clear();
        if self.remote.is_some() {
            self.stop_remote_preview();
            return;
        }
        for session in &mut self.sessions {
            if session.ownership == Ownership::Preview {
                session.stop();
            }
        }
    }

    pub(crate) fn launch_preview(
        &mut self,
        command: &LaunchCommand,
        key: SessionKey,
        title: String,
    ) -> Result<()> {
        self.launch(command, Some(key), title)?;
        self.sessions
            .last_mut()
            .expect("launched preview")
            .ownership = Ownership::Preview;
        self.folder_views.clear();
        Ok(())
    }

    /// Transfer the same PTY into normal ownership; no resume or restart occurs.
    pub(crate) fn promote_into(&mut self, owned: &mut Self, key: &SessionKey) -> bool {
        let Some(index) = self.sessions.iter().position(|s| {
            s.ownership == Ownership::Preview && s.resume_key() == Some(key) && s.stopping.is_none()
        }) else {
            return false;
        };
        if let Some(client) = &self.remote {
            let id = self.sessions[index].id;
            if let Err(error) = client.borrow_mut().ok(Request::Promote(id)) {
                self.input_error = Some(error.to_string());
                return false;
            }
        }
        let mut session = self.sessions.remove(index);
        session.ownership = Ownership::Owned;
        if self.remote.is_none() {
            owned.next_id += 1;
            session.id = owned.next_id;
        } else {
            owned.known.insert(session.id);
            owned.last_poll = None;
        }
        owned
            .folder_views
            .insert(session.folder.clone(), session.id);
        owned.record_control(Some(session.id));
        owned.active = Some(session.id);
        owned.sessions.push(session);
        self.active = None;
        self.visible = false;
        self.folder_views.clear();
        true
    }

    pub fn active_folder(&self) -> Option<std::path::PathBuf> {
        self.sessions
            .iter()
            .find(|s| Some(s.id) == self.active)
            .map(|s| s.folder.clone())
    }
    pub(crate) fn activate(&mut self, id: u64) -> bool {
        match self.activate_checked(id) {
            Ok(attached) => attached,
            Err(error) => {
                self.input_error = Some(error.to_string());
                false
            }
        }
    }

    fn activate_checked(&mut self, id: u64) -> io::Result<bool> {
        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) {
            if let Some(remote) = &mut s.remote {
                let reply = remote.client.borrow_mut().call(Request::Attach(id))?;
                let Reply::Attached(control) = reply else {
                    return Err(io::Error::other("Unexpected terminal attach reply"));
                };
                remote.control = Some(control);
                remote.spectating = false;
                remote.viewport_top = None;
                s.focused = None;
                s.size = (0, 0);
                self.known.insert(id);
            }
            self.last_poll = None;
            self.folder_views.insert(s.folder.clone(), id);
            self.active = Some(id);
            self.record_control(Some(id));
            Ok(true)
        } else {
            Ok(false)
        }
    }
    pub fn attach(&mut self, key: &SessionKey) -> bool {
        let Some(id) = self.hosted_session_id(key) else {
            return false;
        };
        self.sessions
            .iter()
            .any(|session| session.id == id && !session.is_closing())
            && self.activate(id)
    }
    pub fn launch(
        &mut self,
        command: &LaunchCommand,
        key: Option<SessionKey>,
        title: String,
    ) -> Result<()> {
        if self.remote.is_some() {
            return self
                .launch_remote(command, key, title, false)
                .map_err(Into::into);
        }
        self.launch_local(command, key, title, false)?;
        self.record_control(self.active);
        Ok(())
    }

    fn launch_local(
        &mut self,
        command: &LaunchCommand,
        key: Option<SessionKey>,
        title: String,
        clear_env: bool,
    ) -> Result<()> {
        let (rows, cols) = (self.area.height.max(1), self.area.width.max(1));
        let pair = portable_pty::native_pty_system().openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;
        let mut cmd = CommandBuilder::new(&command.executable);
        cmd.args(&command.args);
        cmd.cwd(&command.cwd);
        if clear_env {
            cmd.env_clear();
        }
        for (k, v) in &command.env {
            cmd.env(k, v);
        }
        cmd.env("TERM", "xterm-256color");
        #[cfg(unix)]
        let fd = pair
            .master
            .as_raw_fd()
            .ok_or_else(|| io::Error::other("PTY has no file descriptor"))?;
        // SAFETY: master owns fd throughout duplication and fcntl. Nonblocking
        // master I/O lets workers notice shutdown even if a descendant keeps a slave.
        #[cfg(unix)]
        let readiness = std::sync::Arc::new(
            unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()?,
        );
        #[cfg(unix)]
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        #[cfg(unix)]
        if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1
        {
            return Err(io::Error::last_os_error().into());
        }
        let io_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);
        #[cfg(windows)]
        let job = {
            let mut child = child;
            let owned = child
                .as_raw_handle()
                .ok_or_else(|| io::Error::other("Missing ConPTY process handle"))
                .and_then(|handle| {
                    // The child owns this handle until after the job assignment.
                    crate::platform::ChildJob::new(unsafe {
                        std::os::windows::io::BorrowedHandle::borrow_raw(handle)
                    })
                });
            match owned {
                Ok(job) => (child, job),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error.into());
                }
            }
        };
        #[cfg(windows)]
        let (child, job) = job;
        let pid = child.process_id();
        let (tx, output) = mpsc::sync_channel(32);
        let read_stop = io_stop.clone();
        #[cfg(unix)]
        let read_ready = readiness.clone();
        let output_wake = self.output_wake.clone();
        std::thread::spawn(move || {
            let mut buffer = [0; 8192];
            while !read_stop.load(std::sync::atomic::Ordering::Relaxed) {
                #[cfg(unix)]
                if !io_ready(read_ready.as_raw_fd(), libc::POLLIN) {
                    continue;
                }
                match reader.read(&mut buffer) {
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) =>
                    {
                        continue;
                    }
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send((monotonic_ns(), buffer[..n].to_vec())).is_err() {
                            break;
                        }
                        if let Some(wake) = &output_wake {
                            wake.signal();
                        }
                    }
                }
            }
            drop(tx);
            if let Some(wake) = &output_wake {
                wake.signal();
            }
        });
        let (input, rx) = mpsc::sync_channel::<Vec<u8>>(64);
        let write_stop = io_stop.clone();
        let queued_bytes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let written_bytes = queued_bytes.clone();
        let (write_error, writer_status) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(bytes) = rx.recv() {
                let mut remaining = bytes.as_slice();
                while !remaining.is_empty() {
                    if write_stop.load(std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    #[cfg(unix)]
                    if !io_ready(readiness.as_raw_fd(), libc::POLLOUT) {
                        continue;
                    }
                    match writer.write(remaining) {
                        Ok(0) => {
                            let _ =
                                write_error.send("Terminal input closed before delivery".into());
                            return;
                        }
                        Ok(n) => {
                            written_bytes.fetch_sub(n, std::sync::atomic::Ordering::Relaxed);
                            remaining = &remaining[n..];
                        }
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                            ) =>
                        {
                            continue;
                        }
                        Err(error) => {
                            let _ = write_error
                                .send(format!("Terminal input delivery failed: {error}"));
                            return;
                        }
                    }
                }
            }
        });
        self.next_id += 1;
        self.active = Some(self.next_id);
        self.folder_views.insert(command.cwd.clone(), self.next_id);
        let title_source = titles::Source::from_launch(command);
        self.sessions.push(Session {
            ownership: Ownership::Owned,
            id: self.next_id,
            key,
            codex_activity: None,
            codex_started_at: None,
            codex_waiting: None,
            waiting_sequence: 0,
            title,
            title_thread: None,
            observed_threads: Vec::new(),
            conversation_revision: 0,
            history_visit: None,
            tracks_title: title_source.is_some(),
            switched_conversation: false,
            folder: command.cwd.clone(),
            pty: Some(Pty {
                #[cfg(windows)]
                _job: job,
                master: pair.master,
                child,
                writer: input,
                pending_input: Default::default(),
                queued_bytes,
                delivery_failed: false,
                writer_status,
                output,
                exit: None,
                io_stop,
                output_closed: false,
                title_source,
            }),
            remote: None,
            preview_owner: None,
            controller: None,
            revision: 1,
            reset: 0,
            modes: Default::default(),
            focused: None,
            selection: None,
            click: None,
            pending_mouse_release: None,
            parser: vt100::Parser::new(rows, cols, 2000),
            queries: vte::Parser::new(),
            graphics: Default::default(),
            alternate_scroll: true,
            pid,
            size: (rows, cols),
            stopping: None,
        });
        Ok(())
    }

    pub(crate) fn wake_display_poll(&mut self) {
        self.last_poll = None;
    }

    pub fn poll(&mut self) -> (bool, Vec<ExitNotice>) {
        if self.remote.is_some() {
            return self.poll_remote();
        }
        let mut changed = false;
        let mut exited = Vec::new();
        self.sessions.retain_mut(|s| {
            changed |= tick_selection(
                s,
                self.active == Some(s.id) && self.visible,
                self.area.height,
            );
            let pty = s.pty.as_mut().expect("local PTY");
            if let Ok(error) = pty.writer_status.try_recv() {
                self.input_error = Some(error);
                pty.delivery_failed = true;
                changed = true;
            }
            if let Err(error) = pty.flush_input() {
                if !pty.delivery_failed {
                    self.input_error = Some(error.to_string());
                    changed = true;
                }
                pty.delivery_failed = true;
            }
            let mut received_output = false;
            for chunk in 0..32 {
                let (received_at, bytes) = match pty.output.try_recv() {
                    Ok(bytes) => bytes,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        pty.output_closed = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                };
                changed = true;
                received_output = true;
                if chunk == 31
                    && let Some(wake) = &self.output_wake
                {
                    wake.signal();
                }
                for byte in bytes {
                    s.parser.process(&[byte]);
                    s.graphics.advance(byte, s.parser.screen());
                    if matches!(byte, 0x07 | 0x1b)
                        && let Some(source) = &pty.title_source
                    {
                        let title = s.parser.screen().title();
                        if !s
                            .title_thread
                            .as_ref()
                            .is_some_and(|thread| thread.matches_title(title))
                        {
                            let observed = source.thread(title);
                            let leaves_launch = s.key.as_ref().is_some_and(|key| match &observed {
                                Some(thread) => !thread.matches_key(key),
                                None => s.title_thread.is_some(),
                            });
                            if s.title_thread != observed {
                                s.conversation_revision += 1;
                                if s.title_thread.is_some() || leaves_launch {
                                    // Activity emitted before the identity changed belongs to the old thread.
                                    s.codex_activity = None;
                                    s.codex_started_at = None;
                                    s.codex_waiting = None;
                                }
                            }
                            // After an in-terminal switch, attach through the terminal ID.
                            s.switched_conversation |= leaves_launch;
                            if let Some(thread) = &observed
                                && !s.observed_threads.contains(thread)
                            {
                                s.observed_threads.push(thread.clone());
                            }
                            s.title_thread = observed;
                        }
                    }
                    let mut queries = Queries {
                        cursor: s.parser.screen().cursor_position(),
                        replies: Vec::new(),
                        alternate_scroll: s.alternate_scroll,
                        modes: std::mem::take(&mut s.modes),
                        reset: false,
                        clear_images: false,
                        codex_activity: s.codex_activity,
                    };
                    s.queries.advance(&mut queries, byte);
                    s.alternate_scroll = queries.alternate_scroll;
                    s.modes = queries.modes;
                    if s.codex_activity != queries.codex_activity {
                        s.codex_activity = queries.codex_activity;
                        if s.codex_activity == Some(RuntimeStatus::Running) {
                            s.codex_started_at = received_at;
                        }
                        match s.codex_activity {
                            Some(RuntimeStatus::Waiting { .. }) => {
                                if s.codex_waiting.is_none() {
                                    s.waiting_sequence += 1;
                                    s.codex_waiting = Some(host::HostedWaiting {
                                        sequence: s.waiting_sequence,
                                        first_observed_ns: received_at,
                                    });
                                }
                            }
                            Some(_) => s.codex_waiting = None,
                            // A terminal reset or OSC clear does not prove a
                            // lifecycle transition. Keep the occurrence for a redraw.
                            None => {}
                        }
                    }
                    if queries.reset {
                        s.reset += 1;
                        s.graphics.clear();
                    } else if queries.clear_images {
                        s.graphics.clear_placements();
                    }
                    if queries.reset
                        || s.selection
                            .as_ref()
                            .is_some_and(|selection| !selection.valid(s.parser.screen()))
                    {
                        s.selection = None;
                    }
                    for reply in queries.replies {
                        let _ = pty.write(reply);
                    }
                }
            }
            if received_output {
                s.revision += 1;
            }
            if let Some(selection) = s.selection.as_ref().filter(|_| received_output) {
                let mut current = selection.clone();
                current.update(s.parser.screen(), selection.head);
                if current.text != selection.text {
                    s.selection = None;
                }
            }
            #[cfg(unix)]
            if s.stopping
                .is_some_and(|at| at.elapsed() >= Duration::from_secs(5))
            {
                #[cfg(unix)]
                signal_process_group(s.pid, libc::SIGKILL);
            }
            match pty.child.try_wait() {
                Ok(Some(status)) => {
                    if pty.exit.is_none() {
                        #[cfg(unix)]
                        signal_process_group(s.pid, libc::SIGKILL);
                        s.pid = None;
                        pty.exit = Some(Instant::now());
                    }
                    if !pty.output_closed
                        && pty
                            .exit
                            .is_some_and(|at| at.elapsed() < Duration::from_millis(250))
                    {
                        return true;
                    }
                    let details = if status.success() || s.stopping.is_some() {
                        String::new()
                    } else {
                        format!(
                            " — {}",
                            s.parser
                                .screen()
                                .contents()
                                .chars()
                                .take(1500)
                                .collect::<String>()
                        )
                    };
                    exited.push(ExitNotice {
                        preview_owner: s.preview_owner,
                        id: s.id,
                        exit_verified: true,
                        message: format!("{} exited: {status}{details}", s.title),
                        failed: !status.success() && s.stopping.is_none(),
                        was_active: self.active == Some(s.id),
                    });
                    if self.active == Some(s.id) {
                        self.active = None;
                    }
                    false
                }
                Err(error) => {
                    exited.push(ExitNotice {
                        preview_owner: s.preview_owner,
                        id: s.id,
                        exit_verified: false,
                        message: format!("{}: {error}", s.title),
                        failed: true,
                        was_active: self.active == Some(s.id),
                    });
                    if self.active == Some(s.id) {
                        self.active = None;
                    }
                    false
                }
                Ok(None) => true,
            }
        });
        self.folder_views
            .retain(|_, id| self.sessions.iter().any(|s| s.id == *id));
        (changed || !exited.is_empty(), exited)
    }
    pub async fn shutdown(&mut self) {
        if self.remote.is_some() {
            self.stop_preview();
            self.sessions.clear();
            return;
        }
        for s in &mut self.sessions {
            s.stop();
        }
        while !self.sessions.is_empty() {
            self.poll();
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    pub fn sync_focus(&mut self, focused: bool) -> io::Result<()> {
        for s in &mut self.sessions {
            let focus = focused && self.visible && self.active == Some(s.id);
            if !focus {
                if let Some(selection) = s.selection.as_mut() {
                    selection.dragging = false;
                    selection.edge = 0;
                }
            }
            if let Some(remote) = &s.remote {
                if let Some(control) = remote.control.filter(|_| s.focused != Some(focus)) {
                    remote
                        .client
                        .borrow_mut()
                        .ok(Request::Focus(s.id, control, focus))?;
                    s.focused = Some(focus);
                }
            } else {
                s.focus_child(focus)?;
            }
        }
        Ok(())
    }
    pub fn input_backlogged(&self) -> bool {
        self.sessions.iter().any(|s| {
            s.pty.as_ref().is_some_and(Pty::backlogged)
                || s.remote
                    .as_ref()
                    .is_some_and(|remote| remote.backlogged && remote.control.is_some())
        })
    }
    pub(crate) fn mouse_pressed(&self, id: u64) -> bool {
        self.sessions.iter().find(|s| s.id == id).is_some_and(|s| {
            s.pending_mouse_release.is_some()
                || s.selection
                    .as_ref()
                    .is_some_and(|selection| selection.dragging)
        })
    }

    pub(crate) fn cancel_mouse(&mut self, id: u64) {
        if let Some(session) = self.sessions.iter_mut().find(|s| s.id == id) {
            if let Some(release) = session.pending_mouse_release.take()
                && !release.is_empty()
                && session.writable()
                && let Err(error) = session.write(release)
            {
                self.input_error = Some(error.to_string());
            }
            session.click = None;
            if let Some(selection) = &mut session.selection {
                selection.dragging = false;
                selection.edge = 0;
            }
        }
    }

    pub fn mouse(&mut self, mut mouse: MouseEvent) -> io::Result<Input> {
        use crate::terminal_selection::Selection;
        if !self.visible || self.area.is_empty() {
            return Ok(Input::Pass);
        }
        let inside = self.area.contains((mouse.column, mouse.row).into());
        let Some(s) = self.sessions.iter_mut().find(|s| Some(s.id) == self.active) else {
            return Ok(Input::Pass);
        };
        let selecting = s
            .selection
            .as_ref()
            .is_some_and(|selection| selection.dragging);
        if !inside && !selecting && s.pending_mouse_release.is_none() {
            return Ok(Input::Pass);
        }
        let edge = if mouse.row < self.area.y {
            -1
        } else if mouse.row >= self.area.bottom() {
            1
        } else {
            0
        };
        mouse.column = mouse.column.clamp(self.area.x, self.area.right() - 1);
        mouse.row = mouse.row.clamp(self.area.y, self.area.bottom() - 1);
        let screen = s.parser.screen();
        let local = !s.writable()
            || selecting
            || (s.pending_mouse_release.is_none()
                && (mouse.modifiers.contains(KeyModifiers::SHIFT)
                    || screen.mouse_protocol_mode() == vt100::MouseProtocolMode::None));
        let point = s.view_point(
            self.area.height,
            mouse.row - self.area.y,
            mouse.column - self.area.x,
        );
        if local {
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    let clicks = s
                        .click
                        .filter(|(at, previous, _)| {
                            at.elapsed() < Duration::from_millis(400) && *previous == point
                        })
                        .map_or(1, |(_, _, count)| count % 3 + 1);
                    s.click = Some((Instant::now(), point, clicks));
                    s.selection = Some(Selection::new(screen, point, clicks));
                }
                MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) => {
                    if let Some(selection) =
                        s.selection.as_mut().filter(|selection| selection.dragging)
                    {
                        selection.update(screen, point);
                        selection.edge = edge;
                        if matches!(mouse.kind, MouseEventKind::Up(_)) {
                            selection.dragging = false;
                            selection.edge = 0;
                        }
                    }
                }
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => return self.wheel(mouse),
                _ => (),
            }
        } else {
            let mode = screen.mouse_protocol_mode();
            let send = match mouse.kind {
                MouseEventKind::Moved => mode == vt100::MouseProtocolMode::AnyMotion,
                MouseEventKind::Drag(_) => matches!(
                    mode,
                    vt100::MouseProtocolMode::AnyMotion | vt100::MouseProtocolMode::ButtonMotion
                ),
                MouseEventKind::Up(_) => mode != vt100::MouseProtocolMode::Press,
                _ => true,
            };
            if let MouseEventKind::Down(button) = mouse.kind {
                let release = if mode == vt100::MouseProtocolMode::Press {
                    Vec::new()
                } else {
                    encode_mouse(
                        MouseEvent {
                            kind: MouseEventKind::Up(button),
                            ..mouse
                        },
                        self.area,
                        screen.mouse_protocol_encoding(),
                    )
                };
                s.pending_mouse_release = Some(release);
            }
            if matches!(mouse.kind, MouseEventKind::Up(_)) {
                s.pending_mouse_release = None;
            }
            if send {
                s.write(encode_mouse(
                    mouse,
                    self.area,
                    screen.mouse_protocol_encoding(),
                ))?;
            }
        }
        Ok(Input::Consumed)
    }
    pub fn wheel(&mut self, mouse: MouseEvent) -> io::Result<Input> {
        if !self.visible || !self.area.contains((mouse.column, mouse.row).into()) {
            return Ok(Input::Pass);
        }
        let up = match mouse.kind {
            MouseEventKind::ScrollUp => true,
            MouseEventKind::ScrollDown => false,
            _ => return Ok(Input::Pass),
        };
        let Some(s) = self.sessions.iter_mut().find(|s| Some(s.id) == self.active) else {
            return Ok(Input::Pass);
        };
        let screen = s.parser.screen();
        if s.writable()
            && screen.mouse_protocol_mode() != vt100::MouseProtocolMode::None
            && !mouse.modifiers.contains(KeyModifiers::SHIFT)
        {
            let bytes = encode_mouse(mouse, self.area, screen.mouse_protocol_encoding());
            if !bytes.is_empty() {
                s.write(bytes)?;
            }
        } else if screen.alternate_screen() && s.writable() {
            if s.alternate_scroll && !mouse.modifiers.contains(KeyModifiers::SHIFT) {
                let code = if up { KeyCode::Up } else { KeyCode::Down };
                s.write(
                    encode_key(
                        KeyEvent::new(code, KeyModifiers::NONE),
                        screen.application_cursor(),
                    )
                    .repeat(3),
                )?;
            }
        } else {
            s.scroll_view(self.area.height, if up { -3 } else { 3 });
        }
        Ok(Input::Consumed)
    }
    /// Paste a reviewed single-line draft into the intended terminal only after it has
    /// negotiated bracketed paste. Never fall back to typing it as terminal input.
    pub(crate) fn paste_prepared_draft(&mut self, id: u64, text: &str) -> io::Result<bool> {
        if self.active != Some(id) {
            return Ok(false);
        }
        let Some(session) = self.sessions.iter_mut().find(|session| session.id == id) else {
            return Ok(false);
        };
        let pasted = if let Some(remote) = &session.remote {
            if !remote.supports_prepared_draft {
                return Err(io::Error::other(
                    "The running Tracr terminal host does not support draft paste",
                ));
            }
            let Some(control) = remote.control else {
                return Ok(false);
            };
            match remote
                .client
                .borrow_mut()
                .call(Request::PasteDraft(id, control, text.into()))?
            {
                Reply::Validated(pasted) => pasted,
                _ => return Err(io::Error::other("Unexpected terminal host reply")),
            }
        } else {
            session.paste_prepared_draft(text)?
        };
        if pasted {
            session.parser.set_scrollback(0);
            session.selection = None;
        }
        Ok(pasted)
    }

    pub fn input(&mut self, event: &Event) -> io::Result<Input> {
        self.input_rich(event, None)
    }
    pub fn input_rich(
        &mut self,
        event: &Event,
        rich: Option<&crate::terminal_input::Key>,
    ) -> io::Result<Input> {
        if self.active.is_some()
            && matches!(event, Event::Key(k) if k.kind != KeyEventKind::Release && k.code == KeyCode::Char('b') && k.modifiers.contains(KeyModifiers::CONTROL))
        {
            if matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press) {
                self.background();
            }
            return Ok(Input::Consumed);
        }
        if matches!(event, Event::Key(key) if matches!(key.code,KeyCode::Char('c'|'C')) && (key.modifiers==KeyModifiers::ALT || key.modifiers==KeyModifiers::CONTROL|KeyModifiers::SHIFT))
            && let Some(selection) = self.active_selection()
        {
            if matches!(event,Event::Key(key) if key.kind!=KeyEventKind::Release) {
                self.copy_request = Some(selection.to_owned());
            }
            return Ok(Input::Consumed);
        }
        self.forward_input(event, rich)
    }

    pub(crate) fn active_selection(&self) -> Option<&str> {
        let session = self.sessions.iter().find(|s| Some(s.id) == self.active)?;
        session
            .selection
            .as_ref()
            .map(|selection| selection.text.as_str())
    }

    pub(crate) fn forward_input(
        &mut self,
        event: &Event,
        rich: Option<&crate::terminal_input::Key>,
    ) -> io::Result<Input> {
        let Some(id) = self.active else {
            return Ok(Input::Pass);
        };
        if let Some(index) = self.sessions.iter().position(|s| s.id == id) {
            let s = &mut self.sessions[index];
            if let Event::Key(key) = event
                && key.code == KeyCode::Enter
                && let Some(remote) = &mut s.remote
                && remote.suppress_enter_tail
            {
                if key.kind != KeyEventKind::Repeat {
                    remote.suppress_enter_tail = false;
                }
                if key.kind != KeyEventKind::Press {
                    return Ok(Input::Consumed);
                }
            }
            if !s.writable() {
                if s.remote.as_ref().is_some_and(|remote| !remote.spectating)
                    && matches!(event, Event::Key(key) if key.code == KeyCode::Enter && key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::NONE)
                    && self.activate_checked(id)?
                {
                    self.sessions[index]
                        .remote
                        .as_mut()
                        .unwrap()
                        .suppress_enter_tail = true;
                }
                return Ok(Input::Consumed);
            }
            let bytes = match event {
                Event::Key(key) => s.modes.encode(
                    &rich
                        .cloned()
                        .unwrap_or_else(|| crate::terminal_input::Key::from_event(*key)),
                    s.parser.screen().application_cursor(),
                    s.parser.screen().application_keypad(),
                ),
                Event::Paste(text) => {
                    if s.parser.screen().bracketed_paste() {
                        encode_bracketed_paste(text)
                    } else {
                        text.as_bytes().to_vec()
                    }
                }
                _ => Vec::new(),
            };
            if !bytes.is_empty() {
                s.write(bytes)?;
                s.parser.set_scrollback(0);
                s.selection = None;
            }
        }
        Ok(Input::Consumed)
    }
    pub(crate) fn graphics_view(&self) -> Option<kitty::View<'_>> {
        let session = self.sessions.iter().find(|s| Some(s.id) == self.active)?;
        let screen = session.parser.screen();
        let top = session
            .reader_view(self.area.height)
            .map_or_else(|| screen.viewport_start(), |(top, _)| top);
        Some(kitty::View {
            graphics: &session.graphics,
            session: session.id,
            pane: self.area,
            top,
        })
    }

    pub fn draw(&mut self, frame: &mut Frame<'_>, area: Rect, focused: bool, framed: bool) -> bool {
        self.draw_with_worktree(frame, area, focused, framed, None, None)
    }

    pub(crate) fn draw_with_worktree(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        focused: bool,
        framed: bool,
        worktree: Option<&WorktreeLabel>,
        preview_hint: Option<&str>,
    ) -> bool {
        const TITLE: &str = " Codex ";
        // One cell for the corner and one for the stroke after the title.
        let frame_width = area.width.min(TITLE.len() as u16 + 2);
        let border = crate::tui::workspace_block(focused)
            .borders(Borders::LEFT | Borders::TOP)
            .title(TITLE);
        self.area = if framed { border.inner(area) } else { area };
        let Some(s) = self.sessions.iter_mut().find(|s| Some(s.id) == self.active) else {
            return false;
        };
        if framed {
            frame.render_widget(
                border,
                Rect {
                    width: frame_width,
                    ..area
                },
            );
        }
        let inner = self.area;
        if inner.width == 0 || inner.height == 0 {
            return true;
        }
        let size = if s.remote.is_some() {
            host_size((inner.height, inner.width))
        } else {
            (inner.height, inner.width)
        };
        if s.writable() && s.size != size {
            if let Err(error) = s.resize(size) {
                self.input_error = Some(error.to_string());
            }
        }
        self.visible = true;
        let reader_view = s.reader_view(inner.height);
        if let Some((top, live_top)) = reader_view {
            s.remote.as_mut().unwrap().viewport_top = (top < live_top).then_some(top);
        }
        let screen = s.parser.screen();
        let top_row = reader_view.map_or_else(|| screen.viewport_start(), |(top, _)| top);
        let selected_bounds = s
            .selection
            .as_ref()
            .map(|selection| selection.bounds(screen));
        let height = if reader_view.is_some() {
            inner.height
        } else {
            inner.height.min(screen.size().0)
        };
        let buffer = frame.buffer_mut();
        for y in 0..height {
            let line = top_row + u64::from(y);
            let Some(cells) = screen.history_row_cells(line) else {
                continue;
            };
            for (x, cell) in cells.iter().take(usize::from(inner.width)).enumerate() {
                if cell.is_wide_continuation() {
                    continue;
                }
                let x = x as u16;
                let point = crate::terminal_selection::Point(line, x);
                let selected =
                    selected_bounds.is_some_and(|(start, end)| point >= start && point < end);
                // Ratatui starts each frame with a cleared buffer. Keep its
                // default empty cells, including after an erase in the PTY.
                if cell.is_blank() && !selected {
                    continue;
                }
                let mut style = Style::default()
                    .fg(color(cell.fgcolor()))
                    .bg(color(cell.bgcolor()));
                for (enabled, modifier) in [
                    (cell.bold(), Modifier::BOLD),
                    (cell.italic(), Modifier::ITALIC),
                    (cell.underline(), Modifier::UNDERLINED),
                    (cell.inverse(), Modifier::REVERSED),
                ] {
                    if enabled {
                        style = style.add_modifier(modifier);
                    }
                }
                if selected {
                    style = style.bg(Color::Blue).fg(Color::White);
                }
                let position = (inner.x + x, inner.y + y);
                if !cell.has_contents() {
                    buffer[position].set_symbol(" ").set_style(style);
                } else if let Some(ch) = cell.ascii() {
                    buffer[position]
                        .set_symbol(ch.encode_utf8(&mut [0; 4]))
                        .set_style(style);
                } else {
                    buffer.set_stringn(
                        position.0,
                        position.1,
                        cell.contents(),
                        usize::from(inner.width - x),
                        style,
                    );
                }
            }
        }
        let (row, col) = screen.cursor_position();
        let heading_width = if framed { frame_width } else { 0 };
        let top = Rect::new(
            area.x + heading_width,
            area.y,
            area.width - heading_width,
            1,
        );
        let worktree_line = worktree.map(|label| label.line(top.width));
        let label_width = worktree_line.as_ref().map_or(0, |line| line.width() as u16);
        if let Some(line) = worktree_line {
            if top.width > label_width {
                frame.render_widget(
                    Paragraph::new(" ").style(Style::default().bg(Color::Black)),
                    Rect::new(top.right() - label_width - 1, top.y, 1, 1),
                );
            }
            frame.render_widget(
                Paragraph::new(line).style(Style::default().bg(Color::Black)),
                Rect::new(
                    top.right().saturating_sub(label_width),
                    top.y,
                    label_width,
                    1,
                ),
            );
        }
        let lines_back = reader_view.map_or_else(
            || screen.scrollback() as u64,
            |(top, live_top)| live_top - top,
        );
        if lines_back > 0 || !s.writable() {
            let spectating = s.remote.as_ref().is_some_and(|remote| remote.spectating);
            let label = match (lines_back, s.writable(), spectating) {
                (0, false, true) => " Read-only ".into(),
                (lines, false, true) => format!(" Read-only · ↑ {lines} lines "),
                (0, false, false) => " Read-only · Enter to take control ".into(),
                (lines, false, false) => {
                    format!(" Read-only · ↑ {lines} lines · Enter to take control ")
                }
                (lines, true, _) => format!(" ↑ {lines} lines · type to return "),
            };
            let right = top
                .right()
                .saturating_sub(label_width + u16::from(label_width > 0));
            let width = (label.len() as u16).min(right.saturating_sub(top.x));
            frame.render_widget(
                Paragraph::new(label).style(Style::default().fg(Color::Yellow).bg(Color::Black)),
                Rect::new(right.saturating_sub(width), top.y, width, 1),
            );
        } else if let Some(hint) = preview_hint {
            use unicode_width::UnicodeWidthStr;
            let right = top
                .right()
                .saturating_sub(label_width + u16::from(label_width > 0));
            let width = hint.width() as u16;
            if right.saturating_sub(top.x) >= width + 20 {
                frame.render_widget(
                    Paragraph::new(hint).style(Style::default().fg(Color::Cyan).bg(Color::Black)),
                    Rect::new(right - width, top.y, width, 1),
                );
            }
        }
        if focused
            && s.writable()
            && screen.scrollback() == 0
            && !screen.hide_cursor()
            && row < inner.height
            && col < inner.width
        {
            frame.set_cursor_position((inner.x + col, inner.y + row));
        }
        true
    }
}
fn color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(n) => Color::Indexed(n),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

fn encode_mouse(mouse: MouseEvent, area: Rect, encoding: vt100::MouseProtocolEncoding) -> Vec<u8> {
    let release = matches!(mouse.kind, MouseEventKind::Up(_));
    let button: u16 = match mouse.kind {
        MouseEventKind::ScrollUp => 64,
        MouseEventKind::ScrollDown => 65,
        MouseEventKind::ScrollLeft => 66,
        MouseEventKind::ScrollRight => 67,
        MouseEventKind::Moved => 35,
        MouseEventKind::Down(button)
        | MouseEventKind::Up(button)
        | MouseEventKind::Drag(button) => {
            let button = match button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
            };
            if release && encoding != vt100::MouseProtocolEncoding::Sgr {
                3
            } else {
                button
                    + if matches!(mouse.kind, MouseEventKind::Drag(_)) {
                        32
                    } else {
                        0
                    }
            }
        }
    } + if mouse.modifiers.contains(KeyModifiers::SHIFT) {
        4
    } else {
        0
    } + if mouse.modifiers.contains(KeyModifiers::ALT) {
        8
    } else {
        0
    } + if mouse.modifiers.contains(KeyModifiers::CONTROL) {
        16
    } else {
        0
    };
    let x = mouse.column - area.x + 1;
    let y = mouse.row - area.y + 1;
    match encoding {
        vt100::MouseProtocolEncoding::Sgr => {
            format!("\x1b[<{button};{x};{y}{}", if release { 'm' } else { 'M' }).into_bytes()
        }
        vt100::MouseProtocolEncoding::Default => {
            if x > 223 || y > 223 {
                return vec![];
            }
            vec![
                27,
                b'[',
                b'M',
                (button + 32) as u8,
                (x + 32) as u8,
                (y + 32) as u8,
            ]
        }
        vt100::MouseProtocolEncoding::Utf8 => {
            if x > 2015 || y > 2015 {
                return vec![];
            }
            format!(
                "\x1b[M{}{}{}",
                char::from_u32(u32::from(button) + 32).unwrap(),
                char::from_u32(u32::from(x) + 32).unwrap(),
                char::from_u32(u32::from(y) + 32).unwrap()
            )
            .into_bytes()
        }
    }
}

fn encode_key(key: KeyEvent, application: bool) -> Vec<u8> {
    crate::terminal_input::Modes::default().encode(
        &crate::terminal_input::Key::from_event(key),
        application,
        false,
    )
}

struct Queries {
    reset: bool,
    clear_images: bool,
    modes: crate::terminal_input::Modes,
    alternate_scroll: bool,
    cursor: (u16, u16),
    replies: Vec<Vec<u8>>,
    codex_activity: Option<RuntimeStatus>,
}
impl vte::Perform for Queries {
    fn esc_dispatch(&mut self, _: &[u8], _: bool, byte: u8) {
        if byte == b'c' {
            self.modes = Default::default();
            self.reset = true;
            self.alternate_scroll = true;
            self.codex_activity = None;
        }
    }
    fn csi_dispatch(&mut self, params: &vte::Params, intermediates: &[u8], _: bool, action: char) {
        if let Some(reply) = self.modes.csi(params, intermediates, action) {
            self.replies.push(reply);
        }
        if intermediates == b"?"
            && matches!(action, 'h' | 'l')
            && params.iter().any(|p| p == [1007])
        {
            self.alternate_scroll = action == 'h';
        }
        if intermediates == b"!" && action == 'p' {
            self.alternate_scroll = true;
        }
        let first = params
            .iter()
            .next()
            .and_then(|p| p.first())
            .copied()
            .unwrap_or(0);
        if action == 'J' && first == 2 && intermediates.is_empty() {
            self.clear_images = true;
        }
        let reply = match (action, first, intermediates) {
            ('n', 6, []) => format!("\x1b[{};{}R", self.cursor.0 + 1, self.cursor.1 + 1),
            ('n', 5, []) => "\x1b[0n".into(),
            ('c', 0, []) => "\x1b[?1;2c".into(),
            ('c', 0, [b'>']) => "\x1b[>0;0;0c".into(),

            _ => return,
        };
        self.replies.push(reply.into_bytes());
    }
    fn osc_dispatch(&mut self, params: &[&[u8]], _: bool) {
        if let [b"7501", report] = params {
            // Codex's program-status reports are independent of its rendered text.
            self.codex_activity = match *report {
                b"state=idle:app=codex" | b"state=done:app=codex" => Some(RuntimeStatus::Idle),
                b"state=working:app=codex" => Some(RuntimeStatus::Running),
                b"state=blocked:app=codex" | b"state=blocked:app=codex:kind=auth" => {
                    Some(RuntimeStatus::Waiting {
                        approval: false,
                        input: false,
                    })
                }
                b"state=blocked:app=codex:kind=permission" => Some(RuntimeStatus::Waiting {
                    approval: true,
                    input: false,
                }),
                b"state=blocked:app=codex:kind=question" => Some(RuntimeStatus::Waiting {
                    approval: false,
                    input: true,
                }),
                b"state=error:app=codex" => Some(RuntimeStatus::Error),
                b"state=clear" => None,
                _ => self.codex_activity,
            };
        }
        if params.len() == 2 && params[1] == b"?" {
            let reply = match params[0] {
                b"10" => "\x1b]10;rgb:dddd/dddd/dddd\x1b\\",
                b"11" => "\x1b]11;rgb:0000/0000/0000\x1b\\",
                _ => return,
            };
            self.replies.push(reply.as_bytes().to_vec());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hosted_waiting_occurrences_survive_a_burst_and_controller_change() {
        let home = tempfile::tempdir().unwrap();
        let provider = crate::domain::ProviderId("codex".into());
        let original = SessionKey {
            source_id: crate::config::source_id(&provider, home.path()),
            provider,
            native_id: "01a20206-cc1c-7902-b7de-aaaaa1234567".into(),
        };
        let switched = SessionKey {
            native_id: "01a20206-cc1c-7902-b7de-bbbbb1234567".into(),
            ..original.clone()
        };
        let script = format!(
            r#"import os, tty
tty.setraw(0)
waiting = b'\x1b]7501;state=blocked:app=codex:kind=permission\x07'
working = b'\x1b]7501;state=working:app=codex\x07'
os.write(1, b'\x1b]0;{}\x07' + waiting + working + waiting + b'BURST')
os.read(0, 1)
os.write(1, b'\x1b]7501;state=clear\x07' + waiting + waiting + b'REDRAW')
os.read(0, 1)
os.write(1, b'\x1b]0;{}\x07' + b'SWITCHED')
os.read(0, 1)
"#,
            original.native_id, switched.native_id,
        );
        let mut launch = command(&script);
        launch.args.extend([
            "-c".into(),
            crate::providers::codex::SESSION_ID_TITLE.into(),
        ]);
        launch
            .env
            .push(("CODEX_HOME".into(), home.path().as_os_str().into()));
        let mut manager = Manager::default();
        let terminal = manager
            .host_launch(
                1,
                &launch,
                Some(original.clone()),
                "Test".into(),
                (24, 80),
                false,
            )
            .unwrap();
        let wait_for = |manager: &mut Manager, text: &str| {
            wait(manager, |m| {
                m.sessions[0].parser.screen().contents().contains(text)
            });
        };
        let respond = |manager: &Manager| {
            manager.sessions[0]
                .pty
                .as_ref()
                .unwrap()
                .write(vec![b'\r'])
                .unwrap();
        };

        wait_for(&mut manager, "BURST");
        let event = manager.host_catalog(1, false)[0].codex_waiting.unwrap();
        assert_eq!(event.sequence, 2);
        assert!(event.first_observed_ns.is_some());
        assert_eq!(
            manager.host_session_controller(terminal.id).unwrap().2,
            Some(&original)
        );
        manager.host_attach(2, terminal.id).unwrap();
        assert_eq!(manager.host_catalog(1, false)[0].codex_waiting, Some(event));
        assert_eq!(manager.host_catalog(2, false)[0].codex_waiting, Some(event));

        respond(&manager);
        wait_for(&mut manager, "REDRAW");
        assert_eq!(manager.host_catalog(2, false)[0].codex_waiting, Some(event));

        respond(&manager);
        wait_for(&mut manager, "SWITCHED");
        assert_eq!(
            manager.host_session_controller(terminal.id).unwrap().2,
            Some(&switched)
        );
        assert_eq!(manager.host_catalog(2, false)[0].codex_waiting, None);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn terminal_title_and_activity_share_the_reported_identity() {
        use crate::{
            browser::{Browser, SourceSpec, Update},
            config::{SourceConfig, source_id},
            domain::ProviderId,
            providers::codex::SESSION_ID_TITLE,
        };
        use std::collections::BTreeMap;

        let home = tempfile::tempdir().unwrap();
        let provider = ProviderId("codex".into());
        let source = source_id(&provider, home.path());
        let key = |id: &str| SessionKey {
            provider: provider.clone(),
            source_id: source.clone(),
            native_id: id.into(),
        };
        let original = key("01a20206-cc1c-7902-b7de-aaaaa1234567");
        let switched = key("01a20206-cc1c-7902-b7de-bbbbb1234567");
        let ambiguous = key("01a20206-cc1c-7902-b7de-bbbbb1234568");
        let script = format!(
            "import os, tty\ntty.setraw(0)\n\
             print('\\033]0;{}...\\007\\033]7501;state=working:app=codex\\033\\\\', end='', flush=True)\n\
             os.read(0, 1)\nprint('\\033]0;{}...\\007', end='', flush=True)\nos.read(0, 1)",
            &original.native_id[..29],
            &switched.native_id[..29],
        );
        let mut launch = command(&script);
        launch.args.extend(["-c".into(), SESSION_ID_TITLE.into()]);
        launch
            .env
            .push(("CODEX_HOME".into(), home.path().as_os_str().into()));
        let mut browser = Browser::new(vec![SourceSpec::Codex {
            binary: launch.executable.clone(),
            source: SourceConfig {
                id: source.clone(),
                home: home.path().into(),
            },
        }]);
        let update =
            |browser: &mut Browser, entries: &[(&SessionKey, &str, RuntimeStatus)], error| {
                browser.apply(Update::Live {
                    poll_started: std::time::Instant::now(),
                    unsaved: Default::default(),
                    generation: browser.generation,
                    source: 0,
                    titles: entries
                        .iter()
                        .map(|(key, title, _)| ((*key).clone(), (*title).into()))
                        .collect(),
                    statuses: entries
                        .iter()
                        .map(|(key, _, status)| ((*key).clone(), *status))
                        .collect(),
                    folders: Default::default(),
                    sessions: BTreeMap::new(),
                    error,
                });
            };
        let original_live = (&original, "Original live title", RuntimeStatus::Running);
        let switched_live = (&switched, "Switched live title", RuntimeStatus::Idle);
        update(&mut browser, &[original_live, switched_live], None);

        let mut manager = Manager::default();
        manager
            .launch(&launch, Some(original.clone()), "Stale launch title".into())
            .unwrap();
        let untitled = titles::untitled(&launch.cwd);
        manager
            .launch(
                &command("import sys; sys.stdin.read()"),
                None,
                untitled.clone(),
            )
            .unwrap();
        let assert_row = |manager: &Manager, browser: &Browser, title: &str, status: &str| {
            let session = &manager.sessions[0];
            assert_eq!(manager.display_title(session, browser), title);
            assert_eq!(
                manager
                    .display_status(session, browser, &Default::default())
                    .content,
                status
            );
            let other = &manager.sessions[1];
            assert_eq!(manager.display_title(other, browser), untitled);
            assert_eq!(
                manager
                    .display_status(other, browser, &Default::default())
                    .content,
                "  open"
            );
        };
        wait(&mut manager, |manager| {
            manager.sessions[0].title_thread.is_some()
                && manager.sessions[0].codex_activity == Some(RuntimeStatus::Running)
        });
        manager.tick_titles(&browser).await;
        assert!(manager.owns(&original));
        assert_row(&manager, &browser, "Original live title", "⠋ working");

        manager.sessions[0]
            .pty
            .as_ref()
            .unwrap()
            .write(vec![b'n'])
            .unwrap();
        wait(&mut manager, |manager| {
            manager.sessions[0].switched_conversation
        });
        assert_eq!(manager.sessions[0].codex_activity, None);
        manager.tick_titles(&browser).await;
        assert!(!manager.owns(&original));
        assert!(
            manager
                .host_existing_launch(Some(&original), &launch.cwd, false, false)
                .unwrap()
                .is_none()
        );
        assert_row(&manager, &browser, "Switched live title", "○ idle");

        update(&mut browser, &[], Some("proxy disconnected".into()));
        manager.tick_titles(&browser).await;
        assert_row(&manager, &browser, "Switched live title", "  open");
        update(
            &mut browser,
            &[
                original_live,
                (&switched, "Renamed after reconnect", RuntimeStatus::Running),
            ],
            None,
        );
        manager.tick_titles(&browser).await;
        assert_row(&manager, &browser, "Renamed after reconnect", "⠋ working");

        update(
            &mut browser,
            &[
                switched_live,
                (&ambiguous, "Different session", RuntimeStatus::Running),
            ],
            None,
        );
        manager.tick_titles(&browser).await;
        assert_row(&manager, &browser, &titles::untitled(&launch.cwd), "  open");
        manager.shutdown().await;
    }

    #[test]
    fn worktree_label_resolves_launch_directory_and_cached_status() {
        use crate::git_discovery::{Outcome, Ownership};
        let mut browser = crate::browser::Browser::new(vec![]);
        let common = std::path::PathBuf::from("/project/.git");
        let main = std::path::PathBuf::from("/project");
        let linked = std::path::PathBuf::from("/feature-folder");
        let nested = linked.join("src");
        for (folder, root) in [(&main, &main), (&linked, &linked), (&nested, &linked)] {
            browser.ownership.insert(
                folder.clone(),
                Ownership {
                    generation: 0,
                    previous: None,
                    outcome: Some(Outcome::Repository {
                        repository: crate::git::Directory {
                            common_dir: common.clone(),
                            git_dir: common.clone(),
                        },
                        root: Some(root.clone()),
                    }),
                },
            );
        }
        browser.repositories.insert(
            common.clone(),
            crate::git::Repository {
                remote_name: Some("project".into()),
                common_dir: common.clone(),
                git_dir: common.clone(),
                worktrees: [(&main, "main"), (&linked, "feature/overlay")]
                    .into_iter()
                    .map(|(path, branch)| crate::git::Worktree {
                        path: path.clone(),
                        head: None,
                        branch: Some(format!("refs/heads/{branch}")),
                        bare: false,
                        locked: false,
                        branch_status: None,
                        prunable: false,
                    })
                    .collect(),
            },
        );
        assert!(WorktreeLabel::for_folder(&browser, &main).is_none());
        assert!(WorktreeLabel::for_folder(&browser, std::path::Path::new("/elsewhere")).is_none());
        assert_eq!(
            WorktreeLabel::for_folder(&browser, &nested),
            Some(WorktreeLabel {
                name: "feature/overlay".into(),
                dirty: false
            })
        );
        for counts in [
            crate::worktree_status::Counts {
                staged: 1,
                ..Default::default()
            },
            crate::worktree_status::Counts {
                modified: 1,
                ..Default::default()
            },
            crate::worktree_status::Counts {
                untracked: 1,
                ..Default::default()
            },
        ] {
            browser.worktree_status.insert(linked.clone(), Ok(counts));
            assert!(WorktreeLabel::for_folder(&browser, &nested).unwrap().dirty);
        }
        browser
            .worktree_status
            .insert(linked.clone(), Err("unavailable".into()));
        assert!(!WorktreeLabel::for_folder(&browser, &nested).unwrap().dirty);
        browser.repositories.get_mut(&common).unwrap().worktrees[1].branch = None;
        assert_eq!(
            WorktreeLabel::for_folder(&browser, &nested).unwrap().name,
            "feature-folder"
        );
    }

    #[test]
    fn worktree_label_clips_unicode_and_preserves_dirty_marker() {
        let label = WorktreeLabel {
            name: "界e\u{301}/long".into(),
            dirty: true,
        };
        for width in 0..20 {
            let line = label.line(width);
            assert!(line.width() <= usize::from(width));
            if width > 0 {
                assert!(line.to_string().ends_with('*'));
            }
        }
        assert_eq!(label.line(6).to_string(), "界e\u{301}… *");
        let line = label.line(30);
        assert_eq!(
            line.spans[0].style.fg,
            Some(crate::git_render::BRANCH_COLOR)
        );
        assert_eq!(line.spans[1].style.fg, Some(crate::git_render::DIRTY_COLOR));
    }

    #[test]
    fn worktree_overlay_aligns_without_resizing_and_coexists_with_scrollback() {
        let mut manager = Manager {
            area: Rect::new(0, 0, 40, 10),
            ..Default::default()
        };
        manager
            .launch(&command("import time; time.sleep(30)"), None, "test".into())
            .unwrap();
        let label = WorktreeLabel {
            name: "feature".into(),
            dirty: true,
        };
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 10)).unwrap();
        for (framed, focused) in [(false, true), (true, true), (true, false)] {
            terminal
                .draw(|frame| {
                    manager.draw_with_worktree(
                        frame,
                        frame.area(),
                        focused,
                        framed,
                        Some(&label),
                        None,
                    );
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(39, 0)].symbol(), "*");
            assert_eq!(buffer[(39, 0)].fg, crate::git_render::DIRTY_COLOR);
            assert_eq!(buffer[(31, 0)].symbol(), "f");
            assert_eq!(buffer[(31, 0)].fg, crate::git_render::BRANCH_COLOR);
            assert_eq!(
                manager.sessions[0].size,
                if framed { (9, 39) } else { (10, 40) }
            );
            if framed {
                let (expected_heading, border_color, left_edge) = if focused {
                    ("┏ Codex ━", Color::Rgb(91, 124, 128), "┃")
                } else {
                    ("┌ Codex ─", Color::Rgb(82, 82, 82), "│")
                };
                let heading = (0..9).map(|x| buffer[(x, 0)].symbol()).collect::<String>();
                assert_eq!(heading, expected_heading);
                assert_eq!(buffer[(8, 0)].fg, border_color);
                assert_eq!(buffer[(9, 0)].symbol(), " ");
                assert_eq!(buffer[(39, 1)].symbol(), " ");
                assert_eq!(buffer[(0, 9)].symbol(), left_edge);
                assert_eq!(buffer[(1, 9)].symbol(), " ");
            }
        }
        manager.sessions[0]
            .parser
            .process(&b"output\r\n".repeat(40));
        manager.sessions[0].parser.set_scrollback(5);
        terminal
            .draw(|frame| {
                manager.draw_with_worktree(frame, frame.area(), true, false, Some(&label), None);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let row: String = (0..40).map(|x| buffer[(x, 0)].symbol()).collect();
        assert!(row.contains("lines"));
        assert!(row.ends_with("feature *"));

        terminal
            .draw(|frame| {
                manager.draw_with_worktree(
                    frame,
                    Rect::new(5, 2, 10, 6),
                    true,
                    true,
                    Some(&label),
                    None,
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let row: String = (5..15).map(|x| buffer[(x, 2)].symbol()).collect();
        assert_eq!(row, "┏ Codex ━*");
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }
    #[tokio::test]
    async fn temporary_preview_promotes_same_pty_and_restores_owned_folder() {
        use crate::domain::{ProviderId, SourceId};
        let key = SessionKey {
            provider: ProviderId("codex".into()),
            source_id: SourceId("test".into()),
            native_id: "external".into(),
        };
        let mut owned = Manager::default();
        owned
            .launch(
                &command("import time; time.sleep(30)"),
                None,
                "original".into(),
            )
            .unwrap();
        let original = owned.active;
        let original_views = owned.folder_views.clone();
        let mut preview = Manager {
            area: Rect::new(0, 0, 80, 24),
            ..Manager::default()
        };
        preview
            .launch_preview(
                &command("import time; print('NATIVE_PREVIEW',flush=True); time.sleep(30)"),
                key.clone(),
                "preview".into(),
            )
            .unwrap();
        wait(&mut preview, |m| {
            m.sessions[0]
                .parser
                .screen()
                .contents()
                .contains("NATIVE_PREVIEW")
        });
        assert!(preview.folder_views.is_empty());
        assert_eq!(owned.active, original);
        assert_eq!(owned.folder_views, original_views);
        let pid = preview.sessions[0].pid;
        assert!(preview.promote_into(&mut owned, &key));
        preview.stop_preview();
        assert!(preview.is_empty());
        assert_eq!(owned.sessions.last().unwrap().pid, pid);
        assert!(owned.owns(&key));
        assert_ne!(owned.sessions[0].id, owned.sessions[1].id);
        owned.shutdown().await;
    }

    #[tokio::test]
    async fn temporary_preview_closes_and_reaps_without_touching_owned_client() {
        use crate::domain::{ProviderId, SourceId};
        let key = SessionKey {
            provider: ProviderId("codex".into()),
            source_id: SourceId("test".into()),
            native_id: "external".into(),
        };
        let mut owned = Manager::default();
        owned
            .launch(
                &command("import time; time.sleep(30)"),
                None,
                "original".into(),
            )
            .unwrap();
        let mut preview = Manager {
            area: Rect::new(0, 0, 80, 24),
            ..Manager::default()
        };
        preview
            .launch_preview(
                &command("import time; time.sleep(30)"),
                key,
                "preview".into(),
            )
            .unwrap();
        preview.stop_preview();
        assert!(preview.active.is_none());
        wait(&mut preview, Manager::is_empty);
        assert!(
            owned.sessions[0]
                .pty
                .as_mut()
                .unwrap()
                .child
                .try_wait()
                .unwrap()
                .is_none()
        );
        owned.shutdown().await;
    }

    fn command(script: &str) -> LaunchCommand {
        LaunchCommand {
            executable: "/usr/bin/python3".into(),
            args: vec!["-u".into(), "-c".into(), script.into()],
            cwd: std::env::temp_dir(),
            env: vec![],
        }
    }
    fn wait(manager: &mut Manager, predicate: impl Fn(&Manager) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !predicate(manager) {
            manager.poll();
            assert!(
                Instant::now() < deadline,
                "terminal condition timed out: {:?}",
                manager
                    .sessions
                    .iter()
                    .map(|s| s.parser.screen().contents())
                    .collect::<Vec<_>>()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    #[tokio::test]
    async fn closing_worktree_terminals_requires_a_current_review_and_preserves_other_folders() {
        let fixture = tempfile::tempdir().unwrap();
        let target = fixture.path().join("feature");
        let nested = target.join("src");
        let other = fixture.path().join("feature-other");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir(&other).unwrap();
        let mut manager = Manager::default();
        let mut launch = command("import time; time.sleep(30)");
        launch.cwd = target.clone();
        manager.launch(&launch, None, "Root".into()).unwrap();
        launch.cwd = other;
        manager.launch(&launch, None, "Outside".into()).unwrap();

        let first_review = manager.worktree_terminals(&target);
        assert_eq!(first_review.len(), 1);
        launch.cwd = nested;
        manager.launch(&launch, None, "Nested".into()).unwrap();

        let updated = manager
            .close_worktree_terminals(&target, &first_review)
            .unwrap_err();
        assert_eq!(updated.len(), 2);
        manager.sessions[0].title = "Updated root".into();
        let reviewed = manager
            .close_worktree_terminals(&target, &updated)
            .unwrap_err();
        assert!(
            manager
                .sessions
                .iter()
                .all(|terminal| terminal.stopping.is_none())
        );

        let closing = manager
            .close_worktree_terminals(&target, &reviewed)
            .unwrap();
        assert_eq!(closing, reviewed);
        wait(&mut manager, |manager| manager.sessions.len() == 1);
        assert_eq!(manager.sessions[0].title, "Outside");
        assert!(manager.sessions[0].stopping.is_none());
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn session_history_tracks_control_until_each_terminal_stops() {
        let mut manager = Manager::default();
        let launch = command("import time; time.sleep(60)");
        let key = |name: &str| SessionKey {
            provider: crate::domain::ProviderId("test".into()),
            source_id: crate::domain::SourceId("local".into()),
            native_id: name.into(),
        };
        // First launch identifies itself only after we have switched away.
        manager.launch(&launch, None, "A".into()).unwrap();
        manager.launch(&launch, None, "B".into()).unwrap();
        manager.sessions[0].key = Some(key("A"));
        manager.sessions[1].key = Some(key("B"));
        assert_eq!(manager.session_history(), [key("A")]);
        assert!(manager.attach(&key("A")));
        assert_eq!(manager.session_history(), [key("B")]);
        manager.launch(&launch, None, "C".into()).unwrap();
        manager.sessions[2].key = Some(key("C"));
        assert!(manager.attach(&key("C")));
        assert!(!manager.attach(&key("missing")));
        manager.sync_preview(None, Some(&key("B")));
        assert_eq!(manager.session_history(), [key("A"), key("B")]);
        assert!(Manager::default().session_history().is_empty());

        manager.sessions[0].stop();
        assert_eq!(manager.session_history(), [key("B")]);
        wait(&mut manager, |manager| manager.sessions.len() == 2);
        assert_eq!(manager.session_history(), [key("B")]);
        manager.shutdown().await;
        assert!(manager.session_history().is_empty());
    }

    #[test]
    fn session_previews_preserve_folder_choices_and_processes() {
        let temp = tempfile::tempdir().unwrap();
        let mut manager = Manager::default();
        let mut launch = command("import time; time.sleep(60)");
        launch.cwd = temp.path().into();
        let key = |name: &str| SessionKey {
            provider: crate::domain::ProviderId("preview-test".into()),
            source_id: crate::domain::SourceId("local".into()),
            native_id: name.into(),
        };
        // Assign keys after launch so this test needs no external ownership locks.
        for name in ["first", "second", "third"] {
            manager.launch(&launch, None, name.into()).unwrap();
            manager.sessions.last_mut().unwrap().key = Some(key(name));
        }
        let original = manager.active;
        let pids: Vec<_> = manager.sessions.iter().map(|s| s.pid).collect();
        for name in ["first", "second", "first"] {
            manager.sync_preview(Some(temp.path()), Some(&key(name)));
            let expected = manager
                .sessions
                .iter()
                .find(|s| s.key == Some(key(name)))
                .unwrap()
                .id;
            assert_eq!(manager.active, Some(expected));
            manager.sync_preview(Some(temp.path()), Some(&key(name)));
            assert_eq!(manager.active, Some(expected));
            assert_eq!(
                manager.sessions.iter().map(|s| s.pid).collect::<Vec<_>>(),
                pids
            );
        }
        manager.sync_preview(Some(temp.path()), Some(&key("external")));
        assert_eq!(manager.active, original);
        manager.sync_folder(Some(temp.path()));
        assert_eq!(manager.active, original);
        manager.background();
        manager.sync_preview(Some(temp.path()), Some(&key("first")));
        assert!(manager.active.is_some());
        manager.sync_folder(Some(temp.path()));
        assert_eq!(manager.active, None);
        manager.sync_preview(None, Some(&key("second")));
        assert!(manager.active.is_some());
        manager.sync_folder(None);
        assert_eq!(manager.active, None);
        assert!(manager.attach(&key("third")));
        manager.sync_preview(Some(temp.path()), Some(&key("first")));
        manager.sessions[0].stop();
        wait(&mut manager, |m| m.sessions.len() == 2);
        manager.sync_preview(Some(temp.path()), Some(&key("first")));
        assert_eq!(manager.active, original);
        assert!(manager.attach(&key("second")));
        let selected = manager.active;
        manager.sync_folder(Some(temp.path()));
        assert_eq!(manager.active, selected);
    }

    #[test]
    fn real_readline_and_neovim_accept_nested_editing() {
        let temp = tempfile::tempdir().unwrap();
        let mut manager = Manager {
            area: Rect::new(0, 0, 80, 24),
            ..Manager::default()
        };
        let shell = LaunchCommand {
            executable: "/usr/bin/bash".into(),
            args: vec!["--noprofile".into(), "--norc".into()],
            cwd: temp.path().into(),
            env: vec![("PS1".into(), "TRACR_READY> ".into())],
        };
        manager.launch(&shell, None, "readline".into()).unwrap();
        wait(&mut manager, |m| {
            m.sessions[0]
                .parser
                .screen()
                .contents()
                .contains("TRACR_READY>")
        });
        manager
            .input(&Event::Paste("printf 'READLINE:%s\\n' alpha beta".into()))
            .unwrap();
        manager
            .input(&key(KeyCode::Backspace, KeyModifiers::ALT))
            .unwrap();
        manager
            .input(&key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        wait(&mut manager, |m| {
            m.sessions[0]
                .parser
                .screen()
                .contents()
                .contains("READLINE:alpha")
        });
        assert!(
            !manager.sessions[0]
                .parser
                .screen()
                .contents()
                .contains("READLINE:beta")
        );
        if !std::path::Path::new("/usr/bin/nvim").exists() {
            return;
        }
        let path = temp.path().join("edited.txt");
        let editor = LaunchCommand {
            executable: "/usr/bin/nvim".into(),
            args: vec![
                "--clean".into(),
                "-i".into(),
                "NONE".into(),
                "-n".into(),
                path.as_os_str().to_owned(),
            ],
            cwd: temp.path().into(),
            env: vec![
                (
                    "NVIM_LOG_FILE".into(),
                    temp.path().join("nvim.log").into_os_string(),
                ),
                ("XDG_STATE_HOME".into(), temp.path().into()),
            ],
        };
        manager.launch(&editor, None, "neovim".into()).unwrap();
        wait(&mut manager, |m| {
            m.sessions
                .last()
                .unwrap()
                .parser
                .screen()
                .contents()
                .contains("edited.txt")
        });
        manager
            .input(&key(KeyCode::Char('i'), KeyModifiers::NONE))
            .unwrap();
        wait(&mut manager, |m| {
            m.sessions
                .last()
                .unwrap()
                .parser
                .screen()
                .contents()
                .contains("INSERT")
        });
        manager.input(&Event::Paste("alpha beta".into())).unwrap();
        wait(&mut manager, |m| {
            m.sessions
                .last()
                .unwrap()
                .parser
                .screen()
                .contents()
                .contains("alpha beta")
        });
        manager
            .input(&key(KeyCode::Char('w'), KeyModifiers::CONTROL))
            .unwrap();
        wait(&mut manager, |m| {
            !m.sessions
                .last()
                .unwrap()
                .parser
                .screen()
                .contents()
                .contains("beta")
        });
        manager.input(&Event::Paste("gamma".into())).unwrap();
        wait(&mut manager, |m| {
            m.sessions
                .last()
                .unwrap()
                .parser
                .screen()
                .contents()
                .contains("alpha gamma")
        });
        manager
            .input(&key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        for c in ":wq".chars() {
            manager
                .input(&key(KeyCode::Char(c), KeyModifiers::NONE))
                .unwrap();
        }
        manager
            .input(&key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        wait(&mut manager, |_| {
            std::fs::read_to_string(&path).is_ok_and(|text| text == "alpha gamma\n")
        });
        assert_eq!(std::fs::read_to_string(path).unwrap(), "alpha gamma\n");
    }

    #[test]
    #[ignore = "requires tmux and permission to create a local socket"]
    fn nested_tmux_keeps_readline_editing() {
        if !std::path::Path::new("/usr/bin/tmux").exists() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let socket = temp.path().join("tmux.sock");
        struct Server(std::path::PathBuf);
        impl Drop for Server {
            fn drop(&mut self) {
                let _ = std::process::Command::new("/usr/bin/tmux")
                    .arg("-S")
                    .arg(&self.0)
                    .arg("kill-server")
                    .output();
            }
        }
        let _server = Server(socket.clone());
        let command = LaunchCommand {
            executable: "/usr/bin/tmux".into(),
            args: vec![
                "-S".into(),
                socket.into_os_string(),
                "-f".into(),
                "/dev/null".into(),
                "new-session".into(),
                "/usr/bin/bash --noprofile --norc".into(),
            ],
            cwd: temp.path().into(),
            env: vec![("PS1".into(), "NESTED_READY> ".into())],
        };
        let mut manager = Manager {
            area: Rect::new(0, 0, 80, 24),
            ..Manager::default()
        };
        manager.launch(&command, None, "tmux".into()).unwrap();
        wait(&mut manager, |m| {
            m.sessions[0].parser.screen().contents().contains("bash-")
        });
        manager
            .input(&Event::Paste("printf 'NESTED:%s\\n' alpha beta".into()))
            .unwrap();
        manager
            .input(&key(KeyCode::Backspace, KeyModifiers::ALT))
            .unwrap();
        manager
            .input(&key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        wait(&mut manager, |m| {
            m.sessions[0]
                .parser
                .screen()
                .contents()
                .contains("NESTED:alpha")
        });
        assert!(
            !manager.sessions[0]
                .parser
                .screen()
                .contents()
                .contains("NESTED:beta")
        );
    }

    #[test]
    fn input_queue_preserves_order_under_backpressure_and_reports_disconnect() {
        let mut manager = Manager::default();
        manager
            .launch(
                &command("import time; time.sleep(60)"),
                None,
                "queue".into(),
            )
            .unwrap();
        let (writer, receiver) = mpsc::sync_channel(1);
        let session = &mut manager.sessions[0];
        session.pty.as_mut().unwrap().writer = writer;
        for i in 0u32..256 {
            session.write(i.to_le_bytes().to_vec()).unwrap();
        }
        for i in 0u32..256 {
            assert_eq!(
                receiver.recv_timeout(Duration::from_secs(1)).unwrap(),
                i.to_le_bytes()
            );
            session.pty.as_ref().unwrap().flush_input().unwrap();
        }
        assert!(
            session
                .pty
                .as_ref()
                .unwrap()
                .pending_input
                .borrow()
                .is_empty()
        );
        drop(receiver);
        assert!(session.write(vec![1]).is_err());
    }

    #[test]
    fn negotiated_pty_receives_modified_keys_paste_mouse_and_focus() {
        let mut manager = Manager {
            area: Rect::new(10, 5, 80, 12),
            visible: true,
            ..Manager::default()
        };
        manager
            .launch(
                &command(
                    r#"
import os,tty,time
tty.setraw(0)
os.write(1,b'\x1b[>1u\x1b[?1004h\x1b[?1000h\x1b[?1006h\x1b[?2004hREADY')
expected=b'\x1b[127;5u\x1b[200~hello\nworld\x1b[201~\x1b[<0;3;2M\x1b[<0;3;2m\x1b[<0;3;2M\x1b[<0;3;2m\x1b[I\x1b[O'
data=b''
while len(data)<len(expected): data+=os.read(0,len(expected)-len(data))
os.write(1,b'\r\nMATCH' if data==expected else b'\r\nMISMATCH:'+data.hex().encode())
time.sleep(60)
"#,
                ),
                None,
                "protocol peer".into(),
            )
            .unwrap();
        wait(&mut manager, |m| {
            m.sessions[0].parser.screen().contents().contains("READY")
        });
        manager
            .input(&key(KeyCode::Backspace, KeyModifiers::CONTROL))
            .unwrap();
        manager.input(&Event::Paste("hello\nworld".into())).unwrap();
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            manager
                .mouse(MouseEvent {
                    kind,
                    column: 12,
                    row: 6,
                    modifiers: KeyModifiers::NONE,
                })
                .unwrap();
        }
        manager
            .mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 12,
                row: 6,
                modifiers: KeyModifiers::NONE,
            })
            .unwrap();
        manager.cancel_mouse(manager.active.unwrap());
        manager.sync_focus(true).unwrap();
        manager.sync_focus(false).unwrap();
        wait(&mut manager, |m| {
            m.sessions[0].parser.screen().contents().contains("MATCH")
        });
        assert!(
            !manager.sessions[0]
                .parser
                .screen()
                .contents()
                .contains("MISMATCH")
        );
    }

    #[test]
    fn selection_copy_is_explicit_and_ctrl_c_still_reaches_child() {
        let mut manager = Manager {
            area: Rect::new(0, 0, 40, 8),
            visible: true,
            ..Manager::default()
        };
        manager
            .launch(
                &command("import time; print('alpha beta',flush=True); time.sleep(60)"),
                None,
                "selection".into(),
            )
            .unwrap();
        wait(&mut manager, |m| {
            m.sessions[0]
                .parser
                .screen()
                .contents()
                .contains("alpha beta")
        });
        let mouse = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        manager.mouse(mouse).unwrap();
        manager
            .mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 4,
                ..mouse
            })
            .unwrap();
        assert!(manager.copy_request.is_none());
        manager
            .input(&key(KeyCode::Char('c'), KeyModifiers::ALT))
            .unwrap();
        assert_eq!(manager.copy_request.take().unwrap(), "alpha");
        let (writer, receiver) = mpsc::sync_channel(16);
        manager.sessions[0].pty.as_mut().unwrap().writer = writer;
        manager
            .input(&key(KeyCode::Char('c'), KeyModifiers::CONTROL))
            .unwrap();
        assert_eq!(receiver.recv_timeout(Duration::from_secs(1)).unwrap(), [3]);
        assert!(manager.sessions[0].selection.is_none());
    }

    #[test]
    fn folder_views_keep_processes_and_explicit_background_choices() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let mut manager = Manager {
            area: Rect::new(0, 0, 40, 10),
            ..Manager::default()
        };
        let mut launch = command("import time; print('READY', flush=True); time.sleep(60)");
        launch.cwd = a.clone();
        manager.sync_folder(Some(&a));
        manager.launch(&launch, None, "A".into()).unwrap();
        let first = manager.active.unwrap();
        let pid = manager.sessions[0].pid;
        manager.sync_folder(Some(&b));
        assert_eq!(manager.active, None);
        wait(&mut manager, |m| {
            m.sessions[0].parser.screen().contents().contains("READY")
        });
        launch.cwd = b.clone();
        manager.launch(&launch, None, "B".into()).unwrap();
        let second = manager.active;
        manager.sync_folder(Some(&a));
        assert_eq!(manager.active, Some(first));
        assert_eq!(manager.sessions[0].pid, pid);
        manager
            .input(&key(KeyCode::Char('b'), KeyModifiers::CONTROL))
            .unwrap();
        manager.sync_folder(Some(&b));
        assert_eq!(manager.active, second);
        manager.sync_folder(Some(&a));
        assert_eq!(manager.active, None); // Ctrl+B is remembered.
        manager.activate(first);

        manager.sync_folder(Some(&a));

        manager.sync_folder(None);
        assert_eq!(manager.active, None);
        manager.sync_folder(Some(&a));
        assert_eq!(manager.active, Some(first));

        // A delayed launch in B must not replace A's view.
        manager.launch(&launch, None, "B newer".into()).unwrap();
        let newer = manager.active;
        manager.sync_folder(Some(&a));
        assert_eq!(manager.active, Some(first));
        manager.sync_folder(Some(&b));
        assert_eq!(manager.active, newer);
        manager.sessions.last_mut().unwrap().stop();
        wait(&mut manager, |m| m.sessions.len() == 2);
        manager.sync_folder(Some(&a));
        manager.sync_folder(Some(&b));
        assert_eq!(manager.active, None); // Do not pick another terminal after exit.
        assert!(manager.activate(first));
        assert_eq!(manager.active_folder(), Some(a));
    }

    fn history(parser: &mut vt100::Parser, count: usize) {
        // Codex-style history above a two-line composer: scroll top region only.
        parser.process(b"\x1b[5;1HINPUT\x1b[1;4r\x1b[4;1H");
        for n in 0..count {
            parser.process(format!("\r\n\x1b[31mrow{n:04}界\x1b[0m").as_bytes());
        }
        parser.process(b"\x1b[r\x1b[5;6H");
    }

    #[test]
    fn partial_region_history_is_retained_without_composer_duplicates() {
        let mut parser = vt100::Parser::new(6, 24, 2000);
        history(&mut parser, 30);
        assert!(parser.screen().contents().contains("INPUT"));
        parser.set_scrollback(10);
        assert!(!parser.screen().contents().contains("INPUT"));
        assert!(parser.screen().contents().contains("row0016界"));
        assert_eq!(
            parser.screen().cell(0, 0).unwrap().fgcolor(),
            vt100::Color::Idx(1)
        );
        let before = parser.screen().contents();
        parser.process(b"\x1b[1;4r\x1b[4;1H\r\nnew\x1b[r");
        assert_eq!(parser.screen().contents(), before);
        assert_eq!(parser.screen().scrollback(), 11);
        parser.set_scrollback(0);
        history(&mut parser, 2100);
        parser.set_scrollback(usize::MAX);
        assert_eq!(parser.screen().scrollback(), 2000);
        parser.set_size(8, 30);
        assert_eq!(parser.screen().scrollback(), 2000);
        parser.set_scrollback(0);
        parser.process(b"\x1b[?1049h");
        history(&mut parser, 20);
        parser.set_scrollback(100);
        assert_eq!(parser.screen().scrollback(), 0);
        parser.process(b"\x1b[?1049l");
        parser.set_scrollback(usize::MAX);
        assert_eq!(parser.screen().scrollback(), 2000);
        let mut interior = vt100::Parser::new(6, 24, 2000);
        interior.process(b"\x1b[2;4r\x1b[4;1H");
        interior.process(b"x\r\n".repeat(20).as_slice());
        interior.set_scrollback(100);
        assert_eq!(interior.screen().scrollback(), 0);
    }

    #[test]
    fn wheel_scrolls_history_without_child_keys_and_preserves_folder_position() {
        let mut manager = Manager {
            area: Rect::new(10, 2, 24, 6),
            ..Manager::default()
        };
        manager
            .launch(
                &command("import time; time.sleep(60)"),
                None,
                "scroll".into(),
            )
            .unwrap();
        let folder = manager.active_folder().unwrap();
        manager.sync_folder(Some(&folder));
        manager.visible = true;
        history(&mut manager.sessions[0].parser, 30);
        let (writer, input) = mpsc::sync_channel(16);
        manager.sessions[0].pty.as_mut().unwrap().writer = writer;
        let mouse = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 12,
            row: 3,
            modifiers: KeyModifiers::NONE,
        };
        manager.wheel(mouse).unwrap();
        assert_eq!(manager.sessions[0].parser.screen().scrollback(), 3);
        manager.sync_folder(None);
        manager.sync_folder(Some(&folder));
        assert_eq!(manager.sessions[0].parser.screen().scrollback(), 3);
        manager.wheel(MouseEvent { column: 1, ..mouse }).unwrap();
        assert_eq!(manager.sessions[0].parser.screen().scrollback(), 3);
        manager
            .wheel(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                ..mouse
            })
            .unwrap();
        assert_eq!(manager.sessions[0].parser.screen().scrollback(), 0);
        manager.wheel(mouse).unwrap();
        assert!(input.try_recv().is_err()); // Wheel browsing sends no child input.
        manager.input(&Event::Paste("hello".into())).unwrap();
        assert_eq!(input.try_recv().unwrap(), b"hello");
        assert_eq!(manager.sessions[0].parser.screen().scrollback(), 0);
        manager.wheel(mouse).unwrap();
        manager
            .input(&key(KeyCode::Char('a'), KeyModifiers::NONE))
            .unwrap();
        assert_eq!(manager.sessions[0].parser.screen().scrollback(), 0);
        assert_eq!(input.try_recv().unwrap(), b"a");
        manager.sessions[0]
            .parser
            .process(b"\x1b[?1000h\x1b[?1006h");
        manager.wheel(mouse).unwrap();
        assert_eq!(input.try_recv().unwrap(), b"\x1b[<64;3;2M");
        manager.sessions[0]
            .parser
            .process(b"\x1b[?1000l\x1b[?1049h");
        manager.sessions[0].alternate_scroll = false;
        manager.wheel(mouse).unwrap();
        assert!(input.try_recv().is_err());
        manager.sessions[0].alternate_scroll = true;
        manager.wheel(mouse).unwrap();
        assert_eq!(input.try_recv().unwrap(), b"\x1b[A\x1b[A\x1b[A");
    }

    #[test]
    fn wheel_protocol_coordinates_modifiers_and_alternate_scroll_modes() {
        let area = Rect::new(10, 4, 400, 20);
        let mouse = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 12,
            row: 5,
            modifiers: KeyModifiers::CONTROL,
        };
        assert_eq!(
            encode_mouse(mouse, area, vt100::MouseProtocolEncoding::Sgr),
            b"\x1b[<80;3;2M"
        );
        assert_eq!(
            encode_mouse(mouse, area, vt100::MouseProtocolEncoding::Default),
            b"\x1b[Mp#\""
        );
        assert_eq!(
            encode_mouse(mouse, area, vt100::MouseProtocolEncoding::Utf8),
            b"\x1b[Mp#\""
        );
        assert!(
            encode_mouse(
                MouseEvent {
                    column: 300,
                    ..mouse
                },
                area,
                vt100::MouseProtocolEncoding::Default
            )
            .is_empty()
        );
        let mut parser = vte::Parser::new();
        let mut queries = Queries {
            modes: Default::default(),
            reset: false,
            clear_images: false,
            alternate_scroll: true,
            cursor: (0, 0),
            replies: vec![],
            codex_activity: None,
        };
        for byte in b"\x1b[?1007l" {
            parser.advance(&mut queries, *byte);
        }
        assert!(!queries.alternate_scroll);
        for byte in b"\x1b[?1;1007h" {
            parser.advance(&mut queries, *byte);
        }
        assert!(queries.alternate_scroll);
    }

    #[test]
    fn keys_preserve_child_controls() {
        for (code, mods, expected) in [
            (
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
                b"\x03".as_slice(),
            ),
            (KeyCode::Esc, KeyModifiers::NONE, b"\x1b"),
            (KeyCode::Tab, KeyModifiers::NONE, b"\t"),
            (KeyCode::Enter, KeyModifiers::ALT, b"\x1b\r"),
            (KeyCode::Up, KeyModifiers::NONE, b"\x1b[A"),
            (KeyCode::Left, KeyModifiers::CONTROL, b"\x1b[1;5D"),
            (KeyCode::Char('é'), KeyModifiers::NONE, "é".as_bytes()),
        ] {
            assert_eq!(encode_key(KeyEvent::new(code, mods), false), expected);
        }
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), true),
            b"\x1bOA"
        );
    }
    #[test]
    fn terminal_queries_fragmented_and_confined() {
        let mut parser = vte::Parser::new();
        let mut queries = Queries {
            modes: Default::default(),
            reset: false,
            clear_images: false,
            alternate_scroll: true,
            cursor: (3, 7),
            replies: vec![],
            codex_activity: None,
        };
        for byte in b"\x1b[6n\x1b]11;?\x07\x1b[?u" {
            parser.advance(&mut queries, *byte);
        }
        assert_eq!(queries.replies[0], b"\x1b[4;8R");
        assert_eq!(queries.replies[1], b"\x1b]11;rgb:0000/0000/0000\x1b\\");
        assert_eq!(queries.replies[2], b"\x1b[?0u");
    }

    #[test]
    fn codex_program_reports_distinguish_runtime_states() {
        let mut parser = vte::Parser::new();
        let mut queries = Queries {
            modes: Default::default(),
            reset: false,
            clear_images: false,
            alternate_scroll: true,
            cursor: (0, 0),
            replies: vec![],
            codex_activity: None,
        };
        for (report, expected) in [
            ("idle:app=codex", Some(RuntimeStatus::Idle)),
            ("working:app=codex", Some(RuntimeStatus::Running)),
            (
                "blocked:app=codex:kind=question",
                Some(RuntimeStatus::Waiting {
                    approval: false,
                    input: true,
                }),
            ),
            (
                "blocked:app=codex:kind=permission",
                Some(RuntimeStatus::Waiting {
                    approval: true,
                    input: false,
                }),
            ),
            ("error:app=codex", Some(RuntimeStatus::Error)),
            ("done:app=codex", Some(RuntimeStatus::Idle)),
            ("clear", None),
        ] {
            for byte in format!("\x1b]7501;state={report}\x1b\\").bytes() {
                parser.advance(&mut queries, byte);
            }
            assert_eq!(queries.codex_activity, expected);
        }
    }
    #[test]
    fn tabs_left_arrow_and_alt_f_reach_child() {
        let mut manager = Manager {
            area: Rect::new(0, 0, 80, 24),
            ..Manager::default()
        };
        let script = "import os,tty\ntty.setraw(0)\nprint('READY',flush=True)\nbuf=b''\nwhile True:\n b=os.read(0,1)\n buf+=b\n if b==b'\\r':\n  os.write(1,buf.hex().encode()+b'\\r\\n')\n  buf=b''";
        manager
            .launch(&command(script), None, "test".into())
            .unwrap();
        wait(&mut manager, |m| {
            m.sessions[0].parser.screen().contents().contains("READY")
        });
        let active = manager.active;
        let pid = manager.sessions[0].pid;
        manager.input(&Event::Paste("draft".into())).unwrap();
        let mut expected = b"draft".to_vec();
        manager
            .input(&key(KeyCode::Char('f'), KeyModifiers::ALT))
            .unwrap();
        expected.extend_from_slice(b"\x1bf");
        manager
            .input(&key(KeyCode::Left, KeyModifiers::NONE))
            .unwrap();
        expected.extend_from_slice(b"\x1b[D");
        {
            for (code, modifiers) in [
                (KeyCode::Tab, KeyModifiers::NONE),
                (KeyCode::Tab, KeyModifiers::SHIFT),
                (KeyCode::BackTab, KeyModifiers::SHIFT),
                (KeyCode::BackTab, KeyModifiers::NONE),
            ] {
                for kind in [
                    KeyEventKind::Release,
                    KeyEventKind::Press,
                    KeyEventKind::Repeat,
                ] {
                    let result = manager
                        .input(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind)))
                        .unwrap();
                    assert!(matches!(result, Input::Consumed));
                    if kind != KeyEventKind::Release {
                        expected.extend_from_slice(
                            if code == KeyCode::Tab && modifiers == KeyModifiers::NONE {
                                b"\t"
                            } else {
                                b"\x1b[Z"
                            },
                        );
                    }

                    assert_eq!(manager.active, active);
                    assert_eq!(manager.sessions[0].pid, pid);
                }
            }
        }
        manager
            .input(&key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        expected.push(b'\r');
        let expected = expected
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        wait(&mut manager, |m| {
            m.sessions[0].parser.screen().contents().contains(&expected)
        });
        for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            assert!(matches!(
                manager.input(&key(KeyCode::Tab, modifiers)).unwrap(),
                Input::Consumed
            ));
        }
    }

    #[test]
    fn background_output_reattach_input_resize_and_render() {
        let mut manager = Manager {
            area: Rect::new(0, 0, 40, 10),
            ..Manager::default()
        };
        let script = "import os,tty,time\ntty.setraw(0)\nprint('READY',flush=True)\ntime.sleep(.1)\nprint('BACKGROUND',flush=True)\nwhile True:\n b=os.read(0,1024)\n os.write(1,b.hex().encode()+b'\\r\\n')";
        let session_key = SessionKey {
            provider: crate::domain::ProviderId("test".into()),
            source_id: crate::domain::SourceId("test".into()),
            native_id: format!("test-{}", std::process::id()),
        };
        manager
            .launch(&command(script), Some(session_key.clone()), "test".into())
            .unwrap();
        wait(&mut manager, |m| {
            m.sessions[0].parser.screen().contents().contains("READY")
        });
        let pid = manager.sessions[0].pid;
        assert!(matches!(
            manager
                .input(&key(KeyCode::Char('f'), KeyModifiers::ALT))
                .unwrap(),
            Input::Consumed
        ));

        manager
            .input(&Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('f'),
                KeyModifiers::ALT,
                KeyEventKind::Repeat,
            )))
            .unwrap();

        for (direction, expected) in [
            (KeyCode::Left, "1b5b313b3344"),
            (KeyCode::Right, "1b5b313b3343"),
            (KeyCode::Up, "1b5b313b3341"),
            (KeyCode::Down, "1b5b313b3342"),
        ] {
            assert!(matches!(
                manager.input(&key(direction, KeyModifiers::ALT)).unwrap(),
                Input::Consumed
            ));

            assert!(manager.active.is_some());
            assert_eq!(manager.sessions[0].pid, pid);
            wait(&mut manager, |m| {
                m.sessions[0].parser.screen().contents().contains(expected)
            });
        }
        manager
            .input(&key(KeyCode::Char('f'), KeyModifiers::ALT))
            .unwrap();

        assert_eq!(manager.sessions[0].pid, pid);
        for direction in [KeyCode::Left, KeyCode::Right, KeyCode::Up, KeyCode::Down] {
            assert!(matches!(
                manager.input(&key(direction, KeyModifiers::ALT)).unwrap(),
                Input::Consumed
            ));
            assert!(manager.active.is_some());
        }

        manager
            .input(&key(KeyCode::Char('f'), KeyModifiers::ALT))
            .unwrap();

        assert!(matches!(
            manager
                .input(&key(KeyCode::Char('b'), KeyModifiers::CONTROL))
                .unwrap(),
            Input::Consumed
        ));
        assert_eq!(manager.active, None);

        wait(&mut manager, |m| {
            m.sessions[0]
                .parser
                .screen()
                .contents()
                .contains("BACKGROUND")
        });
        assert!(manager.attach(&session_key));
        assert_eq!(manager.sessions[0].pid, pid);
        manager
            .input(&key(KeyCode::Char('c'), KeyModifiers::CONTROL))
            .unwrap();
        wait(&mut manager, |m| {
            m.sessions[0].parser.screen().contents().contains("03")
        });
        manager.sessions[0].parser.process(b"\x1b[?2004h");
        manager.input(&Event::Paste("a\nb".into())).unwrap();
        wait(&mut manager, |m| {
            m.sessions[0]
                .parser
                .screen()
                .contents()
                .contains("1b5b3230307e610a621b5b3230317e")
        });
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(50, 20)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(Paragraph::new("OUTSIDE"), Rect::new(0, 0, 10, 1));
                manager.draw(frame, Rect::new(10, 2, 30, 12), true, true);
            })
            .unwrap();
        assert_eq!(manager.sessions[0].size, (11, 29));
        assert_eq!(terminal.backend().buffer()[(0, 0)].symbol(), "O");
        assert_eq!(terminal.backend().buffer()[(10, 2)].symbol(), "┏");
        assert_eq!(
            terminal.backend().buffer()[(10, 2)].fg,
            Color::Rgb(91, 124, 128)
        );
        terminal
            .draw(|frame| {
                manager.draw(frame, Rect::new(10, 2, 30, 12), false, true);
            })
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(10, 2)].symbol(), "┌");
        assert_eq!(
            terminal.backend().buffer()[(10, 2)].fg,
            Color::Rgb(82, 82, 82)
        );

        let reviewed = manager.session_terminals(&session_key);
        manager
            .close_session_terminals(&session_key, &reviewed)
            .unwrap();
        wait(&mut manager, |m| m.is_empty());
    }
    #[test]
    fn fast_failure_keeps_final_diagnostic_output() {
        let mut manager = Manager {
            area: Rect::new(0, 0, 60, 10),
            ..Manager::default()
        };
        manager
            .launch(
                &command("import sys; print('specific startup failure', flush=True); sys.exit(7)"),
                None,
                "failed".into(),
            )
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let notices = loop {
            let (_, notices) = manager.poll();
            if !notices.is_empty() {
                break notices;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(notices[0].failed && notices[0].was_active);
        assert!(notices[0].message.contains("specific startup failure"));
        assert!(manager.is_empty());
    }

    #[test]
    fn independent_managers_can_open_the_same_session() {
        let key = SessionKey {
            provider: crate::domain::ProviderId("test".into()),
            source_id: crate::domain::SourceId("test".into()),
            native_id: "shared-session".into(),
        };
        let cmd =
            command("print('READY', flush=True); input(); print('ALIVE', flush=True); input()");
        let mut first = Manager::default();
        let mut second = Manager::default();
        for manager in [&mut first, &mut second] {
            manager.area = Rect::new(0, 0, 80, 24);
            manager
                .launch(&cmd, Some(key.clone()), "shared".into())
                .unwrap();
            wait(manager, |m| {
                m.sessions[0].parser.screen().contents().contains("READY")
            });
        }
        assert_ne!(first.sessions[0].pid, second.sessions[0].pid);
        let pid = first.sessions[0].pid;
        assert!(first.attach(&key));
        assert_eq!(first.sessions.len(), 1);
        assert_eq!(first.sessions[0].pid, pid);
        drop(second);
        first.sessions[0].write(b"\r".to_vec()).unwrap();
        wait(&mut first, |m| {
            m.sessions[0].parser.screen().contents().contains("ALIVE")
        });
    }

    #[test]
    fn failed_spawn_does_not_prevent_retry() {
        let key = SessionKey {
            provider: crate::domain::ProviderId("test".into()),
            source_id: crate::domain::SourceId("test".into()),
            native_id: "retry-session".into(),
        };
        let cmd = command("print('READY', flush=True); input()");
        let mut missing = cmd.clone();
        missing.executable = "/no-such-tracr-test-program".into();
        let mut manager = Manager {
            area: Rect::new(0, 0, 80, 24),
            ..Manager::default()
        };
        assert!(
            manager
                .launch(&missing, Some(key.clone()), "missing".into())
                .is_err()
        );
        assert!(manager.is_empty());
        assert!(manager.active.is_none());
        manager.launch(&cmd, Some(key), "retry".into()).unwrap();
        wait(&mut manager, |m| {
            m.sessions[0].parser.screen().contents().contains("READY")
        });
    }
}
