//! Same-user IPC for the PTYs that outlive a Tracr window.
#[cfg(unix)]
use std::os::{
    fd::{AsRawFd, RawFd},
    unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use crate::platform::windows::verify_peer;
use crate::{
    domain::{LaunchCommand, RuntimeStatus, SessionKey, SessionSummary, SourceId},
    inline_terminal::{DiscardTerminal, ExitNotice, Manager},
    terminal_input::Modes,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
#[cfg(unix)]
use std::fs::File;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
#[cfg(windows)]
use uds_windows::{UnixListener, UnixStream};
#[cfg(windows)]
use windows::{Runtime, is_socket};

mod reviews;
pub(crate) use reviews::ReviewRegistry;
pub use reviews::active_reviews;

pub(crate) use crate::session_focus::PlatformRegistration;

pub(crate) const VERSION: u16 = 8;
const UPGRADE_MESSAGE: &str =
    "Tracr host version mismatch. Finish sessions, close old windows, then retry.";
const DISCONNECTED: &str = "Terminal host disconnected. Reopen Tracr to reconnect.";
const SOCKET: &str = "terminals.sock";
const MAX_REQUEST: usize = 32 * 1024 * 1024;
const MAX_REPLY: usize = 128 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(2);
const MAX_CLIENTS: usize = 64;

pub(crate) type Shared = Rc<RefCell<Client>>;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Target {
    Session(SessionKey),
    Worktree(OsPath),
}

impl Target {
    pub(crate) fn worktree(path: &Path) -> Self {
        Self::Worktree(OsPath::from(path))
    }

    pub(crate) fn matches(&self, key: Option<&SessionKey>, folder: &Path) -> bool {
        match self {
            Self::Session(target) => key == Some(target),
            Self::Worktree(root) => {
                let root = root.path();
                folder.starts_with(&root)
                    || fs::canonicalize(folder).is_ok_and(|path| path.starts_with(root))
            }
        }
    }
}

/// Unix paths, arguments, and environment values can contain non-UTF-8 bytes.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct OsPath(Vec<u8>);

#[cfg(unix)]
fn encode_os(value: &std::ffi::OsStr) -> Vec<u8> {
    value.as_bytes().to_vec()
}
#[cfg(unix)]
fn decode_os(bytes: Vec<u8>) -> OsString {
    OsString::from_vec(bytes)
}
#[cfg(windows)]
fn encode_os(value: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().flat_map(u16::to_le_bytes).collect()
}
#[cfg(windows)]
fn decode_os(bytes: Vec<u8>) -> OsString {
    use std::os::windows::ffi::OsStringExt;
    let units: Vec<_> = bytes
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    OsString::from_wide(&units)
}

impl From<&Path> for OsPath {
    fn from(path: &Path) -> Self {
        Self(encode_os(path.as_os_str()))
    }
}

impl OsPath {
    pub(crate) fn path(&self) -> PathBuf {
        decode_os(self.0.clone()).into()
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Launch {
    executable: OsPath,
    cwd: OsPath,
    args: Vec<Vec<u8>>,
    env: Vec<(Vec<u8>, Vec<u8>)>,
}

impl From<&LaunchCommand> for Launch {
    fn from(command: &LaunchCommand) -> Self {
        Self {
            executable: OsPath::from(command.executable.as_path()),
            cwd: OsPath::from(command.cwd.as_path()),
            args: command.args.iter().map(|arg| encode_os(arg)).collect(),
            env: std::env::vars_os()
                .chain(command.env.iter().cloned())
                .map(|(key, value)| (encode_os(&key), encode_os(&value)))
                .collect(),
        }
    }
}

impl From<Launch> for LaunchCommand {
    fn from(command: Launch) -> Self {
        Self {
            executable: command.executable.path(),
            cwd: command.cwd.path(),
            args: command.args.into_iter().map(decode_os).collect(),
            env: command
                .env
                .into_iter()
                .map(|(key, value)| (decode_os(key), decode_os(value)))
                .collect(),
        }
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Terminal {
    #[serde(default)]
    pub group_pid: Option<u32>,
    pub id: u64,
    pub key: Option<SessionKey>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_thread: Option<crate::inline_terminal::titles::Thread>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observed_threads: Vec<crate::inline_terminal::titles::Thread>,
    #[serde(default)]
    pub tracks_title: bool,
    #[serde(default)]
    pub switched_conversation: bool,
    pub folder: OsPath,
    pub preview: bool,
    pub closing: bool,
    pub control: Option<u64>,
    pub backlogged: bool,
    #[serde(default)]
    pub supports_prepared_draft: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_activity: Option<RuntimeStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_waiting: Option<HostedWaiting>,
}

/// A lifecycle occurrence on one hosted terminal. Match the terminal's current
/// exact conversation before using it, and pair the sequence with the terminal ID.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct HostedWaiting {
    pub sequence: u64,
    /// CLOCK_MONOTONIC nanoseconds when the host first received the report.
    pub first_observed_ns: Option<u64>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct ViewCursor {
    pub id: u64,
    pub revision: u64,
    pub reset: u64,
    pub history: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphics_revision: Option<u64>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Display {
    pub cursor: ViewCursor,
    pub screen: vt100::ScreenView,
    pub modes: Modes,
    pub alternate_scroll: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<crate::inline_terminal::kitty::Image>>,
}

/// A snapshot of an exact display and controller. Revalidate before platform activation.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Destination {
    pub view: u64,
    pub terminal: u64,
    pub key: Option<SessionKey>,
    pub platform: Option<PlatformRegistration>,
    display_generation: u64,
    conversation_revision: u64,
    control: u64,
}

impl Destination {
    fn focuses_elsewhere(&self, client: u64) -> bool {
        self.view != client && self.platform.is_some()
    }

    pub(crate) fn navigation_target(&self) -> NavigationTarget {
        NavigationTarget {
            id: self.terminal,
            key: self.key.clone(),
            conversation_revision: Some(self.conversation_revision),
        }
    }
}

/// Guard an existing terminal by the caller's known session identity and,
/// for a previously selected destination, the host's conversation revision.
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct NavigationTarget {
    pub id: u64,
    pub key: Option<SessionKey>,
    pub conversation_revision: Option<u64>,
}

impl NavigationTarget {
    pub(crate) fn new(id: u64, key: Option<&SessionKey>) -> Self {
        Self {
            id,
            key: key.cloned(),
            conversation_revision: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum DestinationLookup {
    Absent,
    Here,
    Elsewhere(Destination),
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum WorkspaceTab {
    Folders,
    Git,
    Sessions,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum WorkspaceRow {
    #[default]
    Session,
    Folder(OsPath),
    Commit(String),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum WorkspaceGitRow {
    Commit(String),
    Session(SessionKey),
    WorkingChanges(OsPath),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct WorkspaceHandoff {
    pub tab: WorkspaceTab,
    #[serde(default)]
    pub tree_over_git: bool,
    #[serde(default)]
    pub git_row: Option<WorkspaceGitRow>,
    #[serde(default)]
    pub search_control: Option<usize>,
    #[serde(default)]
    pub search_selected: Option<SessionKey>,
    #[serde(default)]
    pub actions_focused: bool,
    #[serde(default)]
    pub git_inspection: Option<(bool, usize)>,
    // Preserve this discriminator when relaying between clients that have an Active sessions tab.
    #[serde(default)]
    pub active_sessions: bool,
    #[serde(default)]
    pub row: WorkspaceRow,
    pub selected: SessionKey,
    pub search_query: String,
    // Older terminal hosts require this wire field. New clients derive it from the directory.
    #[serde(default)]
    pub global_search: bool,
    pub selected_folder: Option<OsPath>,
    pub deep_search: bool,
    pub include_archived: bool,
}

/// The reviewed target and dialog position travel together. The receiver resumes
/// the ordinary Stop workflow against this snapshot.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct StopConfirmation {
    pub state: OsPath,
    pub binary: OsPath,
    pub home: OsPath,
    pub source_id: SourceId,
    pub session: SessionSummary,
    pub cwd: Option<OsPath>,
    pub focus: usize,
    pub scroll: u16,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct ViewDisplay {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ActiveReview>,
    pub swap_epoch: u64,
    pub terminal: Option<u64>,
    #[serde(default)]
    pub folder: Option<OsPath>,
    pub stop: Option<StopConfirmation>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct SwapSource {
    pub generation: u64,
    pub session: Option<(u64, u64)>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct SwappedView {
    pub epoch: u64,
    pub outgoing: Option<u64>,
    pub outgoing_key: Option<SessionKey>,
    pub incoming: Option<Terminal>,
    pub stop: Option<StopConfirmation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct ReviewedProcess {
    pub terminal: crate::inline_terminal::DiscardTerminal,
    pub observed_threads: Vec<crate::inline_terminal::titles::Thread>,
    pub writers: crate::providers::codex_standalone::GroupWriters,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Request {
    Hello(u16),
    NotificationChannel,
    WatchDisplays(u64),
    ViewFolder {
        instance: String,
        window: String,
    },
    FindSessionWindow(String),
    RevalidateSessionWindow(String, Destination),
    RegisterView(Option<PlatformRegistration>),
    PublishDisplay(Box<ViewDisplay>),
    BeginStop(u64, SessionKey),
    Swap {
        source: SwapSource,
        epoch: u64,
        destination: Destination,
    },
    LookupDestination(u64),
    RevalidateDestination(Destination),
    HandoffWorkspace {
        destination: Destination,
        handoff: Box<WorkspaceHandoff>,
    },
    OpenExisting {
        target: NavigationTarget,
        fallback: bool,
    },
    Spectate(NavigationTarget),
    Poll {
        preview: bool,
        active: Option<u64>,
        cursor: Option<ViewCursor>,
        rows: Vec<u64>,
        exits: u64,
        swap_epoch: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        graphics: bool,
    },
    Launch {
        command: Box<Launch>,
        key: Option<SessionKey>,
        title: String,
        size: (u16, u16),
        preview: bool,
        only_if_empty: bool,
        observe_existing: bool,
    },
    Attach(u64),
    Promote(u64),
    Stop(u64),
    Input(u64, u64, Vec<u8>),
    PasteDraft(u64, u64, String),
    Resize(u64, u64, (u16, u16)),
    Focus(u64, u64, bool),
    CloseVerified(SessionKey, OsPath, Vec<ReviewedProcess>),
    CloseReviewed(Target, Vec<u64>),
    Reserve(Target),
    Release,
}

/// Published by the view that owns the launcher. The process stays local to
/// that view even when its terminal is transferred to another window.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ActiveReview {
    pub key: SessionKey,
    pub pid: u32,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Reply {
    Ok,
    NotificationChannel(u64),
    Error(String),
    Poll {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reviews: Vec<ActiveReview>,
        terminals: Vec<Terminal>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        focus_elsewhere: Option<BTreeSet<u64>>,
        display: Option<Box<Display>>,
        exits: Vec<ExitNotice>,
        exit_cursor: u64,
        swap: Option<Box<SwappedView>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<Box<WorkspaceHandoff>>,
    },
    Launched(Box<Terminal>),
    Existing(u64),
    Registered {
        view: u64,
        generation: u64,
    },
    Folder(Option<OsPath>),
    SessionWindow(SessionWindowLookup),
    Published(u64),
    Destination(DestinationLookup),
    Validated(bool),
    Attached(u64),
    Reviewed {
        changed: bool,
        terminals: Vec<DiscardTerminal>,
    },
}

#[derive(Deserialize, Serialize)]
pub(crate) enum SessionWindowLookup {
    Missing,
    Ambiguous,
    Stale,
    Found(Box<Destination>),
}

#[derive(Serialize)]
pub struct SessionWindowReport {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    window: Option<crate::session_focus::VerifiedWindow>,
}

impl SessionWindowReport {
    fn error(status: &'static str) -> Self {
        Self {
            status,
            window: None,
        }
    }
    pub fn success(&self) -> bool {
        self.status == "ok"
    }
}

impl Reply {
    fn launched(terminal: Terminal) -> Self {
        Self::Launched(Box::new(terminal))
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ConnectError {
    #[error("{UPGRADE_MESSAGE}")]
    Incompatible,
    #[error("Terminal notifications are unavailable. Try opening the session again. {0}")]
    Notifications(io::Error),
    #[error("Could not connect to the Tracr terminal host. Try opening the session again. {0}")]
    Transport(#[from] io::Error),
}

impl ConnectError {
    pub(crate) fn trace_stage(&self) -> &'static str {
        match self {
            Self::Incompatible => "terminal_host_incompatible",
            Self::Notifications(_) => "terminal_host_notification_failed",
            Self::Transport(_) => "terminal_host_connection_failed",
        }
    }
}

pub(crate) struct Client {
    stream: Option<UnixStream>,
    notifications: Option<UnixStream>,
    startup_error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DisplayNotice {
    Idle,
    Ready,
    Lost,
}

impl Client {
    pub(crate) fn connect(observe: impl FnOnce(&'static str)) -> Self {
        match Self::open() {
            Ok(client) => {
                observe("terminal_host_notifications");
                client
            }
            Err(error) => {
                observe(error.trace_stage());
                Self {
                    stream: None,
                    notifications: None,
                    startup_error: Some(error.to_string()),
                }
            }
        }
    }

    fn open() -> Result<Self, ConnectError> {
        let runtime = Runtime::open()?;
        let socket = runtime.socket();
        let start = Instant::now();
        let mut last_spawn: Option<Instant> = None;
        loop {
            let error = match UnixStream::connect(&socket) {
                Ok(stream) => {
                    verify_peer(&stream)?;
                    stream.set_read_timeout(Some(DEADLINE))?;
                    stream.set_write_timeout(Some(DEADLINE))?;
                    let mut stream = stream;
                    match send(&mut stream, &Request::Hello(VERSION), MAX_REQUEST)
                        .and_then(|()| receive(&mut stream, MAX_REPLY))
                    {
                        Ok(Reply::Ok) => {
                            let mut client = Self {
                                stream: Some(stream),
                                notifications: None,
                                startup_error: None,
                            };
                            client.notifications = Some(
                                open_notifications(&socket, &mut client)
                                    .map_err(ConnectError::Notifications)?,
                            );
                            client.register_view(None)?;
                            return Ok(client);
                        }
                        Ok(Reply::Error(_)) => return Err(ConnectError::Incompatible),
                        Ok(_) => {
                            return Err(
                                io::Error::other("Unexpected terminal host handshake").into()
                            );
                        }
                        Err(error) => error,
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    // Retry if the previous host was releasing its lock as a window opened.
                    if last_spawn.is_none_or(|last| last.elapsed() >= Duration::from_millis(250)) {
                        spawn()?;
                        last_spawn = Some(Instant::now());
                    }
                    error
                }
                Err(error) => return Err(error.into()),
            };
            if start.elapsed() >= DEADLINE {
                return Err(error.into());
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    pub(crate) fn retry_startup(
        &mut self,
        observe: impl FnOnce(&'static str),
    ) -> Result<(), String> {
        // Retry only when this window never acquired a connection. After a
        // live disconnect the window can still hold IDs from the old host.
        if self.startup_error.is_some() {
            *self = Self::connect(observe);
        }
        match self.unavailable_reason() {
            Some(reason) => Err(reason.into()),
            None => Ok(()),
        }
    }

    pub(crate) fn register_view(
        &mut self,
        platform: Option<PlatformRegistration>,
    ) -> io::Result<(u64, u64)> {
        match self.call(Request::RegisterView(platform))? {
            Reply::Registered { view, generation } => Ok((view, generation)),
            _ => Err(io::Error::other(
                "Unexpected terminal view registration reply",
            )),
        }
    }

    pub(crate) fn unavailable_reason(&self) -> Option<&str> {
        (!self.online()).then(|| self.startup_error.as_deref().unwrap_or(DISCONNECTED))
    }

    pub fn online(&self) -> bool {
        self.stream.is_some()
    }

    pub(crate) fn peer_pid(&self) -> Option<u32> {
        verify_peer(self.stream.as_ref()?).ok()
    }

    #[cfg(unix)]
    pub(crate) fn notification_fd(&self) -> Option<RawFd> {
        self.notifications.as_ref().map(AsRawFd::as_raw_fd)
    }

    #[cfg(windows)]
    pub(crate) fn notification_fd(&self) -> Option<usize> {
        use std::os::windows::io::AsRawSocket;
        self.notifications
            .as_ref()
            .map(|s| s.as_raw_socket() as usize)
    }

    pub(crate) fn take_display_notification(&mut self) -> DisplayNotice {
        let mut buffer = [0; 32];
        let Some(stream) = &mut self.notifications else {
            return DisplayNotice::Idle;
        };
        match stream.read(&mut buffer) {
            Ok(n) if n != 0 => DisplayNotice::Ready,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                DisplayNotice::Idle
            }
            _ => {
                self.notifications = None;
                DisplayNotice::Lost
            }
        }
    }

    pub fn call(&mut self, request: Request) -> io::Result<Reply> {
        let stream = self.stream.as_mut().ok_or_else(|| {
            io::Error::other(
                self.startup_error
                    .as_deref()
                    .unwrap_or(DISCONNECTED)
                    .to_owned(),
            )
        })?;
        match send(stream, &request, MAX_REQUEST).and_then(|()| receive(stream, MAX_REPLY)) {
            Ok(Reply::Error(error)) => Err(io::Error::other(error)),
            Ok(reply) => Ok(reply),
            Err(error) => {
                self.stream = None;
                self.notifications = None;
                Err(io::Error::other(format!(
                    "Terminal host disconnected: {error}"
                )))
            }
        }
    }

    pub fn ok(&mut self, request: Request) -> io::Result<()> {
        match self.call(request)? {
            Reply::Ok => Ok(()),
            _ => Err(io::Error::other("Unexpected terminal host reply")),
        }
    }
}

/// Query an existing terminal host without starting one.
pub fn view_folder(window: &str) -> Option<PathBuf> {
    let instance = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let runtime = Runtime::open_directory(false).ok()?;
    let mut stream = UnixStream::connect(runtime.socket()).ok()?;
    verify_peer(&stream).ok()?;
    stream.set_read_timeout(Some(DEADLINE)).ok()?;
    stream.set_write_timeout(Some(DEADLINE)).ok()?;
    send(&mut stream, &Request::Hello(VERSION), MAX_REQUEST).ok()?;
    if !matches!(receive(&mut stream, MAX_REPLY).ok()?, Reply::Ok) {
        return None;
    }
    send(
        &mut stream,
        &Request::ViewFolder {
            instance,
            window: window.into(),
        },
        MAX_REQUEST,
    )
    .ok()?;
    match receive(&mut stream, MAX_REPLY).ok()? {
        Reply::Folder(Some(folder)) => {
            Some(folder.path()).filter(|path| path.is_absolute() && path.is_dir())
        }
        _ => None,
    }
}

/// Read the existing host catalog without launching a host or attaching a view.
#[cfg(target_os = "linux")]
pub(crate) fn move_catalog() -> io::Result<(u32, Vec<Terminal>)> {
    let mut stream = UnixStream::connect(Runtime::open_directory(false)?.socket())?;
    let pid = verify_peer(&stream)?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.set_write_timeout(Some(Duration::from_millis(500)))?;
    send(&mut stream, &Request::Hello(VERSION), MAX_REQUEST)?;
    if !matches!(receive(&mut stream, MAX_REPLY)?, Reply::Ok) {
        return Err(io::Error::other("Incompatible terminal host"));
    }
    send(
        &mut stream,
        &Request::Poll {
            preview: false,
            active: None,
            cursor: None,
            rows: vec![],
            exits: 0,
            swap_epoch: 0,
            graphics: false,
        },
        MAX_REQUEST,
    )?;
    match receive(&mut stream, MAX_REPLY)? {
        Reply::Poll { terminals, .. } => Ok((pid, terminals)),
        _ => Err(io::Error::other("Unavailable terminal inventory")),
    }
}

/// Resolve a live controlling view without creating a host or changing focus.
pub fn session_window(session_id: &str) -> SessionWindowReport {
    use crate::session_focus;
    if session_id.is_empty() {
        return SessionWindowReport::error("missing");
    }
    let runtime = match Runtime::open_directory(false) {
        Ok(runtime) => runtime,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return SessionWindowReport::error("missing");
        }
        Err(_) => return SessionWindowReport::error("platform"),
    };
    let stream = match UnixStream::connect(runtime.socket()) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return SessionWindowReport::error("missing");
        }
        Err(_) => return SessionWindowReport::error("platform"),
    };
    session_window_on_stream(stream, session_id, session_focus::verified_window)
}

fn session_window_on_stream(
    mut stream: UnixStream,
    session_id: &str,
    verify: impl FnOnce(
        &PlatformRegistration,
    ) -> Result<
        crate::session_focus::VerifiedWindow,
        crate::session_focus::FocusError,
    >,
) -> SessionWindowReport {
    use crate::session_focus::FocusError;
    if verify_peer(&stream).is_err()
        || stream.set_read_timeout(Some(DEADLINE)).is_err()
        || stream.set_write_timeout(Some(DEADLINE)).is_err()
    {
        return SessionWindowReport::error("platform");
    }
    if !matches!(
        send(&mut stream, &Request::Hello(VERSION), MAX_REQUEST)
            .and_then(|()| receive(&mut stream, MAX_REPLY)),
        Ok(Reply::Ok)
    ) {
        return SessionWindowReport::error("unsupported");
    }
    let response = send(
        &mut stream,
        &Request::FindSessionWindow(session_id.into()),
        MAX_REQUEST,
    )
    .and_then(|()| receive(&mut stream, MAX_REPLY));
    let destination = match response {
        Ok(Reply::SessionWindow(SessionWindowLookup::Found(destination))) => destination,
        Ok(Reply::SessionWindow(SessionWindowLookup::Missing)) => {
            return SessionWindowReport::error("missing");
        }
        Ok(Reply::SessionWindow(SessionWindowLookup::Ambiguous)) => {
            return SessionWindowReport::error("ambiguous");
        }
        Ok(Reply::SessionWindow(SessionWindowLookup::Stale)) => {
            return SessionWindowReport::error("stale");
        }
        _ => return SessionWindowReport::error("unsupported"),
    };
    let Some(registration) = destination.platform.as_ref() else {
        return SessionWindowReport::error("unsupported");
    };
    let window = match verify(registration) {
        Ok(window) => window,
        Err(FocusError::Unsupported) => return SessionWindowReport::error("unsupported"),
        Err(FocusError::Ambiguous) => return SessionWindowReport::error("ambiguous"),
        Err(FocusError::Stale) => return SessionWindowReport::error("stale"),
        Err(FocusError::Platform) => return SessionWindowReport::error("platform"),
    };
    let response = send(
        &mut stream,
        &Request::RevalidateSessionWindow(session_id.into(), *destination),
        MAX_REQUEST,
    )
    .and_then(|()| receive(&mut stream, MAX_REPLY));
    match response {
        Ok(Reply::Validated(true)) => (),
        Ok(Reply::Validated(false)) => return SessionWindowReport::error("stale"),
        _ => return SessionWindowReport::error("platform"),
    }
    SessionWindowReport {
        status: "ok",
        window: Some(window),
    }
}

fn open_notifications(socket: &Path, client: &mut Client) -> io::Result<UnixStream> {
    // Keep readiness messages separate from framed command replies.
    let mut stream = UnixStream::connect(socket)?;
    verify_peer(&stream)?;
    stream.set_read_timeout(Some(DEADLINE))?;
    stream.set_write_timeout(Some(DEADLINE))?;
    send(&mut stream, &Request::Hello(VERSION), MAX_REQUEST)?;
    if !matches!(receive(&mut stream, MAX_REPLY)?, Reply::Ok) {
        return Err(io::Error::other("Terminal notification handshake failed"));
    }
    send(&mut stream, &Request::NotificationChannel, MAX_REQUEST)?;
    let Reply::NotificationChannel(id) = receive(&mut stream, MAX_REPLY)? else {
        return Err(io::Error::other("Terminal notifications unavailable"));
    };
    stream.set_nonblocking(true)?;
    client.ok(Request::WatchDisplays(id))?;
    Ok(stream)
}

fn send(stream: &mut UnixStream, value: &impl Serialize, limit: usize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > limit {
        return Err(io::Error::other(
            "Terminal host message exceeds its size limit",
        ));
    }
    stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
    stream.write_all(&bytes)
}

fn receive<T: DeserializeOwned>(stream: &mut UnixStream, limit: usize) -> io::Result<T> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length > limit {
        return Err(io::Error::other(
            "Terminal host message exceeds its size limit",
        ));
    }
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(unix)]
struct Runtime {
    directory: File,
}

#[cfg(unix)]
fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
impl Runtime {
    fn open() -> io::Result<Self> {
        Self::open_directory(true)
    }
    fn open_directory(create: bool) -> io::Result<Self> {
        let directory = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map_or_else(
                || {
                    let system = PathBuf::from(format!("/run/user/{}", uid()));
                    if system.is_dir() {
                        system.join("tracr")
                    } else {
                        PathBuf::from(format!("/tmp/tracr-{}", uid()))
                    }
                },
                |path| path.join("tracr"),
            );
        if create {
            match fs::DirBuilder::new().mode(0o700).create(&directory) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error),
            }
        }
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(directory)?;
        let metadata = directory.metadata()?;
        if metadata.uid() != uid() || metadata.mode() & 0o777 != 0o700 {
            return Err(io::Error::other(
                "Terminal host runtime directory must be private",
            ));
        }
        Ok(Self { directory })
    }

    fn path(&self, name: &str) -> PathBuf {
        // Keep the path below the Linux socket address limit, even in long worktree paths.
        PathBuf::from(format!("/proc/self/fd/{}", self.directory.as_raw_fd())).join(name)
    }

    fn socket(&self) -> PathBuf {
        self.path(SOCKET)
    }
}

#[cfg(unix)]
fn verify_peer(stream: &UnixStream) -> io::Result<u32> {
    let mut credential = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the kernel writes at most size bytes into the credential buffer.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            credential.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful SO_PEERCRED returns a fully initialized ucred.
    if size as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::other("Invalid terminal host peer credentials"));
    }
    let credential = unsafe { credential.assume_init() };
    if credential.uid != uid() || credential.pid <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Terminal host peer UID mismatch",
        ));
    }
    Ok(credential.pid as u32)
}

fn spawn() -> io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("--terminal-host-internal")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: the pre-exec closure only calls async-signal-safe setsid.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x08000000);
    #[cfg(unix)]
    unsafe {
        command.current_dir("/").pre_exec(|| {
            if libc::setsid() == -1 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = command.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[derive(Clone)]
pub(crate) struct OutputWake {
    pending: Arc<AtomicBool>,
    sender: mpsc::SyncSender<Event>,
}

impl OutputWake {
    pub(crate) fn signal(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            // A full queue already guarantees another host iteration.
            let _ = self.sender.try_send(Event::OutputReady);
        }
    }
}

enum Event {
    OutputReady,
    Request(u64, Request, mpsc::Sender<Reply>),
    NotificationChannel(u64, UnixStream, mpsc::Sender<Reply>),
    Disconnected(u64),
}

fn serve_stream(id: u64, mut stream: UnixStream, events: mpsc::SyncSender<Event>) {
    #[cfg(windows)]
    if stream.set_nonblocking(false).is_err() {
        let _ = events.send(Event::Disconnected(id));
        return;
    }
    let _ = stream.set_write_timeout(Some(DEADLINE));
    let _ = stream.set_read_timeout(Some(DEADLINE));
    let mut ready = false;
    let mut notification_channel = false;
    while let Ok(request) = receive(&mut stream, MAX_REQUEST) {
        let reply = if !ready {
            ready = matches!(request, Request::Hello(VERSION));
            if ready {
                let _ = stream.set_read_timeout(None);
                Reply::Ok
            } else {
                Reply::Error(UPGRADE_MESSAGE.into())
            }
        } else {
            let (respond, received) = mpsc::channel();
            let event = match request {
                Request::NotificationChannel if !notification_channel => {
                    let Ok(writer) = stream.try_clone() else {
                        break;
                    };
                    notification_channel = true;
                    Event::NotificationChannel(id, writer, respond)
                }
                _ if notification_channel => break,
                _ => Event::Request(id, request, respond),
            };
            if events.send(event).is_err() {
                break;
            }
            let Ok(reply) = received.recv() else { break };
            reply
        };
        if send(&mut stream, &reply, MAX_REPLY).is_err() || !ready {
            break;
        }
    }
    let _ = events.send(Event::Disconnected(id));
}

/// Internal CLI entry point. The window starts this process detached from its terminal.
#[doc(hidden)]
pub async fn run() -> io::Result<()> {
    use crate::platform::TracrOpenOptions;
    let runtime = Runtime::open()?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .private()
        .no_follow()
        .open(runtime.path("terminals.lock"))?;
    // SAFETY: the file remains open for as long as the host owns the socket.
    match fs2::FileExt::try_lock_exclusive(&lock) {
        Ok(()) => (),
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            return Ok(());
        }
        Err(error) => return Err(error),
    }
    let socket = runtime.socket();
    match fs::symlink_metadata(&socket) {
        #[cfg(windows)]
        Ok(_) if is_socket(&socket)? => fs::remove_file(&socket)?,
        #[cfg(unix)]
        Ok(meta) if meta.file_type().is_socket() && meta.uid() == uid() => {
            fs::remove_file(&socket)?
        }
        Ok(_) => return Err(io::Error::other("Unsafe terminal socket path")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(&socket)?;
    let result = serve(listener).await;
    let _ = fs::remove_file(&socket);
    result
}

async fn serve(listener: UnixListener) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    for signal in [libc::SIGTERM, libc::SIGINT] {
        signal_hook::flag::register(signal, stop.clone())?;
    }
    let (tx, rx) = mpsc::sync_channel(MAX_CLIENTS);
    let output_wake = OutputWake {
        pending: Arc::new(AtomicBool::new(false)),
        sender: tx.clone(),
    };
    let mut host = Host::default();
    host.manager.output_wake = Some(output_wake.clone());
    let mut next_client = 0;
    let mut idle = Instant::now();
    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
        for _ in 0..MAX_CLIENTS {
            match listener.accept() {
                Ok((stream, _))
                    if host.clients.len() < MAX_CLIENTS && verify_peer(&stream).is_ok() =>
                {
                    next_client += 1;
                    let id = next_client;
                    host.clients.insert(id, ClientState::default());
                    let tx = tx.clone();
                    std::thread::spawn(move || serve_stream(id, stream, tx));
                }
                Ok(_) => (),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        // Clear first so output racing with a bounded drain schedules another pass.
        output_wake.pending.store(false, Ordering::Release);
        host.tick();
        host.notify_displays();
        if let Ok(event) = rx.recv_timeout(Duration::from_millis(10)) {
            host.event(event);
            for event in rx.try_iter().take(MAX_CLIENTS - 1) {
                host.event(event);
            }
        }
        if host.manager.is_empty() && host.clients.is_empty() {
            if idle.elapsed() >= DEADLINE {
                break;
            }
        } else {
            idle = Instant::now();
        }
    }
    host.manager.shutdown().await;
    Ok(())
}

#[derive(Default)]
struct DisplayWatch {
    panels: [Option<WatchedDisplay>; 2],
    swap_epoch: u64,
    workspace_notified: bool,
}

struct WatchedDisplay {
    id: u64,
    revision: Option<(u64, u64)>,
    notified: bool,
}

struct NotificationChannel {
    stream: UnixStream,
    window: Option<(u64, DisplayWatch)>,
}

#[derive(Default)]
struct ClientState {
    reservation: Option<Target>,
    view: Option<RegisteredView>,
}

#[derive(Default)]
struct RegisteredView {
    platform: Option<PlatformRegistration>,
    display: ViewDisplay,
    generation: u64,
    pending_swap: Option<OutgoingView>,
    pending_workspace: Option<(Destination, Box<WorkspaceHandoff>)>,
}

struct OutgoingView {
    terminal: Option<u64>,
    key: Option<SessionKey>,
}

#[derive(Default)]
struct Host {
    manager: Manager,
    clients: BTreeMap<u64, ClientState>,
    notifications: BTreeMap<u64, NotificationChannel>,
    exit_cursor: u64,
    exits: std::collections::VecDeque<(u64, ExitNotice)>,
}

#[cfg(unix)]
fn notify(stream: &UnixStream) -> io::Result<()> {
    let byte = 1u8;
    // SAFETY: write one byte without blocking the host or raising SIGPIPE.
    let result = unsafe {
        libc::send(
            stream.as_raw_fd(),
            (&byte as *const u8).cast(),
            1,
            libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
        )
    };
    if result == 1 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // A full socket already has unread wakeups.
    if error.kind() == io::ErrorKind::WouldBlock {
        Ok(())
    } else {
        Err(error)
    }
}

#[cfg(windows)]
fn notify(mut stream: &UnixStream) -> io::Result<()> {
    stream.write_all(&[1])
}

impl Host {
    fn tick(&mut self) {
        let (_, exits) = self.manager.poll();
        for exit in exits {
            self.exit_cursor += 1;
            self.exits.push_back((self.exit_cursor, exit));
            if self.exits.len() > 256 {
                self.exits.pop_front();
            }
        }
    }

    fn notify_displays(&mut self) {
        self.notifications.retain(|_, channel| {
            let Some((client, watch)) = &mut channel.window else {
                return true;
            };
            if let Some(view) = self
                .clients
                .get(client)
                .and_then(|state| state.view.as_ref())
                && (watch.swap_epoch != view.display.swap_epoch
                    || (view.pending_workspace.is_some() && !watch.workspace_notified))
            {
                match notify(&channel.stream) {
                    Ok(()) => {
                        watch.swap_epoch = view.display.swap_epoch;
                        watch.workspace_notified = view.pending_workspace.is_some();
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                    Err(_) => return false,
                }
            }
            for (index, panel) in watch.panels.iter_mut().enumerate() {
                let Some(panel) = panel.as_mut() else {
                    continue;
                };
                if panel.notified
                    || panel.revision == self.manager.host_revision(*client, index == 1, panel.id)
                {
                    continue;
                }
                match notify(&channel.stream) {
                    Ok(()) => panel.notified = true,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                    Err(_) => return false,
                }
            }
            true
        });
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::OutputReady => (),
            Event::NotificationChannel(id, stream, respond) => {
                self.notifications.insert(
                    id,
                    NotificationChannel {
                        stream,
                        window: None,
                    },
                );
                let _ = respond.send(Reply::NotificationChannel(id));
            }
            Event::Request(id, request, respond) => {
                let reply = self
                    .request(id, request)
                    .unwrap_or_else(|error| Reply::Error(error.to_string()));
                let _ = respond.send(reply);
            }
            Event::Disconnected(id) => {
                self.clients.remove(&id);
                self.notifications.retain(|channel_id, channel| {
                    if *channel_id == id {
                        return false;
                    }
                    if channel
                        .window
                        .as_ref()
                        .is_some_and(|(client, _)| *client == id)
                    {
                        let _ = channel.stream.shutdown(std::net::Shutdown::Both);
                        return false;
                    }
                    true
                });
                self.manager.host_disconnect(id);
            }
        }
    }

    fn destination(&self, id: u64) -> Option<Destination> {
        let (view, control, key) = self.manager.host_session_controller(id)?;
        let conversation_revision = self.manager.host_conversation_revision(id)?;
        let registration = self.clients.get(&view)?.view.as_ref()?;
        (registration.pending_swap.is_none() && registration.display.terminal == Some(id)).then(
            || Destination {
                view,
                terminal: id,
                key: key.cloned(),
                platform: registration.platform.clone(),
                display_generation: registration.generation,
                conversation_revision,
                control,
            },
        )
    }

    fn find_session_window(&self, native_id: &str) -> SessionWindowLookup {
        let mut ids = self
            .manager
            .host_catalog(0, false)
            .into_iter()
            .filter_map(|entry| {
                self.manager
                    .host_exact_key(entry.id)
                    .filter(|key| key.native_id == native_id)
                    .map(|_| entry.id)
            });
        let Some(id) = ids.next() else {
            return SessionWindowLookup::Missing;
        };
        if ids.next().is_some() {
            return SessionWindowLookup::Ambiguous;
        }
        match self.destination(id) {
            Some(destination) => SessionWindowLookup::Found(Box::new(destination)),
            None => SessionWindowLookup::Stale,
        }
    }

    fn handoff_workspace(
        &mut self,
        client: u64,
        destination: Destination,
        handoff: Box<WorkspaceHandoff>,
    ) -> bool {
        if destination.view == client
            || destination.platform.is_none()
            || self.destination(destination.terminal).as_ref() != Some(&destination)
        {
            return false;
        }
        let target = NavigationTarget {
            key: Some(handoff.selected.clone()),
            ..destination.navigation_target()
        };
        if self.manager.host_check_navigation_target(&target).is_err() {
            return false;
        }
        let view = self
            .registered_view(destination.view)
            .expect("validated terminal view");
        if view.pending_workspace.is_some() {
            return false;
        }
        view.pending_workspace = Some((destination, handoff));
        true
    }

    fn take_workspace_handoff(
        &mut self,
        client: u64,
        active: Option<u64>,
    ) -> Option<Box<WorkspaceHandoff>> {
        let (destination, handoff) = self
            .registered_view(client)
            .ok()?
            .pending_workspace
            .take()?;
        (active == Some(destination.terminal)
            && self.destination(destination.terminal).as_ref() == Some(&destination))
        .then_some(handoff)
    }

    fn registered_view(&mut self, client: u64) -> io::Result<&mut RegisteredView> {
        self.clients
            .get_mut(&client)
            .and_then(|client| client.view.as_mut())
            .ok_or_else(|| io::Error::other("Terminal view must register before publishing"))
    }

    fn swap_in_progress(&self, terminal: u64) -> bool {
        self.clients
            .values()
            .filter_map(|client| client.view.as_ref())
            .any(|view| view.pending_swap.is_some() && view.display.terminal == Some(terminal))
    }

    fn swap(
        &mut self,
        client: u64,
        source: SwapSource,
        epoch: u64,
        destination: &Destination,
    ) -> io::Result<Reply> {
        let stale =
            || io::Error::other("The displayed sessions changed. Reopen Actions and try again.");
        if client == destination.view
            || self.destination(destination.terminal).as_ref() != Some(destination)
        {
            return Err(stale());
        }
        let requester = self
            .clients
            .get(&client)
            .and_then(|state| state.view.as_ref())
            .ok_or_else(stale)?;
        if requester.pending_swap.is_some()
            || requester.display.swap_epoch != epoch
            || requester.generation != source.generation
            || requester.display.terminal != source.session.map(|(id, _)| id)
        {
            return Err(stale());
        }
        let source_key = match source.session {
            Some((id, token)) => {
                let display = self.destination(id).ok_or_else(stale)?;
                if (display.view, display.control) != (client, token) {
                    return Err(stale());
                }
                display.key
            }
            None => None,
        };
        let remote = self.clients[&destination.view]
            .view
            .as_ref()
            .expect("validated view");
        let source_stop = requester
            .display
            .stop
            .as_ref()
            .filter(|stop| Some(&stop.session.key) == source_key.as_ref())
            .cloned();
        let destination_stop = remote
            .display
            .stop
            .as_ref()
            .filter(|stop| Some(&stop.session.key) == destination.key.as_ref())
            .cloned();

        // The host handles requests serially. Both PTYs and both display
        // registrations have been checked before changing either controller.
        self.manager
            .host_attach(client, destination.terminal)
            .expect("validated hosted terminal");
        if let Some((id, _)) = source.session {
            self.manager
                .host_attach(destination.view, id)
                .expect("validated hosted terminal");
        }
        for (view, terminal, key, incoming, stop) in [
            (
                client,
                source.session.map(|(id, _)| id),
                source_key,
                Some(destination.terminal),
                destination_stop,
            ),
            (
                destination.view,
                Some(destination.terminal),
                destination.key.clone(),
                source.session.map(|(id, _)| id),
                source_stop,
            ),
        ] {
            let state = self.registered_view(view).expect("validated view");
            state.generation += 1;
            state.display.swap_epoch += 1;
            state.display.folder = None;
            state.display.terminal = incoming;
            state.display.stop = stop;
            state.pending_swap = Some(OutgoingView { terminal, key });
        }
        Ok(Reply::Ok)
    }

    fn request(&mut self, client: u64, request: Request) -> io::Result<Reply> {
        let manager = &mut self.manager;
        match request {
            Request::Hello(_) | Request::NotificationChannel => {
                Err(io::Error::other("Unexpected terminal host handshake"))
            }
            Request::WatchDisplays(id) => {
                let channel = self
                    .notifications
                    .get_mut(&id)
                    .filter(|channel| channel.window.is_none())
                    .ok_or_else(|| io::Error::other("Terminal notification channel unavailable"))?;
                channel.window = Some((client, DisplayWatch::default()));
                Ok(Reply::Ok)
            }
            Request::ViewFolder { instance, window } => {
                let mut views = self
                    .clients
                    .values()
                    .filter_map(|client| client.view.as_ref())
                    .filter(|view| {
                        view.platform
                            .as_ref()
                            .is_some_and(|p| p.matches_window(&instance, &window))
                    });
                let folder = views.next().and_then(|view| view.display.folder.clone());
                Ok(Reply::Folder(folder.filter(|_| views.next().is_none())))
            }
            Request::FindSessionWindow(native_id) => {
                Ok(Reply::SessionWindow(self.find_session_window(&native_id)))
            }
            Request::RevalidateSessionWindow(native_id, destination) => Ok(Reply::Validated(
                matches!(self.find_session_window(&native_id), SessionWindowLookup::Found(current) if *current == destination),
            )),
            Request::RegisterView(platform) => {
                if platform
                    .as_ref()
                    .is_some_and(|platform| !platform.fits_host_wire())
                {
                    return Err(io::Error::other(
                        "Invalid terminal view platform registration",
                    ));
                }
                let view = self
                    .clients
                    .get_mut(&client)
                    .expect("connected client")
                    .view
                    .get_or_insert_with(RegisteredView::default);
                if view.platform != platform {
                    view.platform = platform;
                    view.generation += 1;
                }
                Ok(Reply::Registered {
                    view: client,
                    generation: view.generation,
                })
            }
            Request::PublishDisplay(mut display) => {
                // The host can win a swap while the TUI draws an older frame.
                // That frame must never overwrite the host's assignment.
                let terminal = display.terminal.filter(|id| manager.host_has_session(*id));
                display.terminal = terminal;
                display.stop = display.stop.filter(|stop| {
                    terminal.is_some_and(|id| {
                        manager
                            .host_check_conversation(id, &stop.session.key)
                            .is_ok()
                    })
                });
                let view = self.registered_view(client)?;
                if display.swap_epoch != view.display.swap_epoch {
                    return Ok(Reply::Validated(false));
                }
                if display.terminal != view.display.terminal {
                    view.generation += 1;
                }
                view.display = *display;
                view.pending_swap = None;
                Ok(Reply::Published(view.generation))
            }
            Request::BeginStop(epoch, key) => {
                let view = self.registered_view(client)?;
                if view.display.swap_epoch != epoch {
                    return Ok(Reply::Validated(false));
                }
                if view
                    .display
                    .stop
                    .as_ref()
                    .is_some_and(|stop| stop.session.key == key)
                {
                    view.display.stop = None;
                }
                Ok(Reply::Validated(true))
            }
            Request::Swap {
                source,
                epoch,
                destination,
            } => self.swap(client, source, epoch, &destination),
            Request::LookupDestination(id) => {
                let lookup = match self.destination(id) {
                    Some(destination) if destination.view == client => DestinationLookup::Here,
                    Some(destination) => DestinationLookup::Elsewhere(destination),
                    None => DestinationLookup::Absent,
                };
                Ok(Reply::Destination(lookup))
            }
            Request::RevalidateDestination(destination) => Ok(Reply::Validated(
                self.destination(destination.terminal).as_ref() == Some(&destination),
            )),
            Request::HandoffWorkspace {
                destination,
                handoff,
            } => Ok(Reply::Validated(self.handoff_workspace(
                client,
                destination,
                handoff,
            ))),
            Request::OpenExisting { target, fallback } => {
                let id = target.id;
                if self.swap_in_progress(id) {
                    return Err(io::Error::other(
                        "This session is being swapped. Try opening it again shortly.",
                    ));
                }
                self.manager.host_check_navigation_target(&target)?;
                match self.destination(id) {
                    Some(destination) if destination.view == client => (),
                    Some(_) if fallback => (),
                    Some(destination) if destination.focuses_elsewhere(client) => {
                        return Ok(Reply::Destination(DestinationLookup::Elsewhere(
                            destination,
                        )));
                    }
                    _ => {
                        self.manager.host_attach(client, id)?;
                    }
                }
                self.manager
                    .host_session_entry(client, id)
                    .map(Reply::launched)
            }
            Request::Spectate(target) => {
                manager.host_check_navigation_target(&target)?;
                let terminal = manager.host_session_entry(client, target.id)?;
                if terminal.control.is_some() {
                    return Err(io::Error::other("This view already controls the session"));
                }
                Ok(Reply::launched(terminal))
            }
            Request::Poll {
                preview,
                active,
                cursor,
                rows,
                exits,
                swap_epoch,
                graphics,
            } => {
                let workspace = if preview {
                    None
                } else {
                    self.take_workspace_handoff(client, active)
                };
                let mut reviews = Vec::new();
                let mut focus_elsewhere = BTreeSet::new();
                if !preview {
                    for (&other, client_state) in &self.clients {
                        // The publishing view uses its current local state, never a
                        // delayed echo of its own previous frame.
                        if other != client
                            && let Some(review) = client_state
                                .view
                                .as_ref()
                                .and_then(|view| view.display.review.as_ref())
                        {
                            reviews.push(review.clone());
                        }
                        if other != client
                            && let Some(id) = client_state
                                .view
                                .as_ref()
                                .and_then(|view| view.display.terminal)
                            && self
                                .destination(id)
                                .is_some_and(|destination| destination.focuses_elsewhere(client))
                            && !self.swap_in_progress(id)
                        {
                            focus_elsewhere.insert(id);
                        }
                    }
                }
                let manager = &mut self.manager;
                let swap = (!preview)
                    .then(|| self.clients[&client].view.as_ref())
                    .flatten()
                    .filter(|view| view.display.swap_epoch != swap_epoch)
                    .and_then(|view| Some((view, view.pending_swap.as_ref()?)))
                    .map(|(view, outgoing)| {
                        let incoming = view
                            .display
                            .terminal
                            .and_then(|id| manager.host_session_entry(client, id).ok());
                        Box::new(SwappedView {
                            epoch: view.display.swap_epoch,
                            outgoing: outgoing.terminal,
                            outgoing_key: outgoing.key.clone(),
                            stop: incoming.as_ref().and(view.display.stop.clone()),
                            incoming,
                        })
                    });
                let active = match &swap {
                    Some(swap) => swap.incoming.as_ref().map(|terminal| terminal.id),
                    None => active,
                };
                for channel in self.notifications.values_mut() {
                    if let Some((window, watch)) = &mut channel.window
                        && *window == client
                    {
                        if !preview {
                            watch.swap_epoch = swap.as_ref().map_or(swap_epoch, |swap| swap.epoch);
                            watch.workspace_notified = false;
                        }
                        watch.panels[usize::from(preview)] = active.map(|id| WatchedDisplay {
                            id,
                            revision: manager.host_revision(client, preview, id),
                            notified: false,
                        });
                    }
                }
                Ok(Reply::Poll {
                    reviews,
                    terminals: manager.host_catalog(client, preview),
                    focus_elsewhere: Some(focus_elsewhere),
                    display: active
                        .and_then(|id| {
                            manager.host_display(client, preview, id, cursor, &rows, graphics)
                        })
                        .map(Box::new),
                    exits: self
                        .exits
                        .iter()
                        .filter(|(sequence, exit)| {
                            *sequence > exits
                                && if preview {
                                    exit.preview_owner == Some(client)
                                } else {
                                    exit.preview_owner.is_none()
                                }
                        })
                        .map(|(_, exit)| exit.clone())
                        .collect(),
                    exit_cursor: self.exit_cursor,
                    swap,
                    workspace,
                })
            }
            Request::Launch {
                command,
                key,
                title,
                size,
                preview,
                only_if_empty,
                observe_existing,
            } => {
                let command = LaunchCommand::from(*command);
                if self
                    .clients
                    .values()
                    .filter_map(|client| client.reservation.as_ref())
                    .any(|target| target.matches(key.as_ref(), &command.cwd))
                {
                    return Err(io::Error::other(
                        "A session or worktree operation is using this folder",
                    ));
                }
                if let Some(id) = manager.host_existing_launch(
                    key.as_ref(),
                    &command.cwd,
                    preview,
                    only_if_empty,
                )? {
                    if observe_existing {
                        return Ok(Reply::Existing(id));
                    }
                    if self.swap_in_progress(id) {
                        return Err(io::Error::other(
                            "This session is being swapped. Try opening it again shortly.",
                        ));
                    }
                    self.manager.host_attach(client, id)?;
                    return self
                        .manager
                        .host_session_entry(client, id)
                        .map(Reply::launched);
                }
                if !manager.host_can_launch(client, preview) {
                    return Err(io::Error::other("Too many Tracr terminals are open"));
                }
                manager
                    .host_launch(client, &command, key, title, size, preview)
                    .map(Reply::launched)
            }
            Request::Attach(id) => {
                if self.swap_in_progress(id) {
                    return Err(io::Error::other(
                        "This session is being swapped. Try opening it again shortly.",
                    ));
                }
                self.manager.host_attach(client, id).map(Reply::Attached)
            }
            Request::Promote(id) => {
                manager.host_promote(client, id)?;
                Ok(Reply::Ok)
            }
            Request::Stop(id) => {
                manager.host_stop(client, id)?;
                Ok(Reply::Ok)
            }
            Request::Input(id, control, bytes) => {
                manager.host_input(client, id, control, bytes)?;
                Ok(Reply::Ok)
            }
            Request::PasteDraft(id, control, text) => manager
                .host_paste_draft(client, id, control, &text)
                .map(Reply::Validated),
            Request::Resize(id, control, size) => {
                manager.host_resize(client, id, control, size)?;
                Ok(Reply::Ok)
            }
            Request::Focus(id, control, focus) => {
                manager.host_focus(client, id, control, focus)?;
                Ok(Reply::Ok)
            }
            Request::CloseVerified(key, home, groups) => {
                let (changed, terminals) = manager.host_close_verified(&key, &home.path(), &groups);
                Ok(Reply::Reviewed { changed, terminals })
            }
            Request::CloseReviewed(target, ids) => {
                let (changed, terminals) = manager.host_close_reviewed(&target, &ids);
                Ok(Reply::Reviewed { changed, terminals })
            }
            Request::Reserve(target) => {
                if !manager.host_matching(&target).is_empty() {
                    return Err(io::Error::other(
                        "Matching terminals opened. Review them before continuing.",
                    ));
                }
                if manager.host_stop_matching_previews(&target) {
                    return Err(io::Error::other(
                        "Matching terminal previews are closing. Retry once they exit.",
                    ));
                }
                if self
                    .clients
                    .values()
                    .any(|client| client.reservation.as_ref() == Some(&target))
                {
                    return Err(io::Error::other(
                        "Another Tracr window is operating on this target",
                    ));
                }
                let held = &mut self
                    .clients
                    .get_mut(&client)
                    .expect("connected client")
                    .reservation;
                if held.is_some() {
                    return Err(io::Error::other("Tracr is already performing an operation"));
                }
                *held = Some(target);
                Ok(Reply::Ok)
            }
            Request::Release => {
                self.clients
                    .get_mut(&client)
                    .expect("connected client")
                    .reservation = None;
                Ok(Reply::Ok)
            }
        }
    }
}

pub(crate) mod path_codec {
    use super::*;

    pub fn serialize<S: serde::Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
        OsPath::from(path).serialize(serializer)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PathBuf, D::Error> {
        Ok(OsPath::deserialize(deserializer)?.path())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn host_with_clients() -> Host {
        Host {
            clients: [(1, ClientState::default()), (2, ClientState::default())].into(),
            ..Host::default()
        }
    }

    fn launch(host: &mut Host, client: u64, preview: bool) -> io::Result<Terminal> {
        launch_with_policy(host, client, preview, None, false)
    }

    fn launch_with_policy(
        host: &mut Host,
        client: u64,
        preview: bool,
        key: Option<SessionKey>,
        only_if_empty: bool,
    ) -> io::Result<Terminal> {
        let reply = host.request(client, launch_request(preview, key, only_if_empty, false)?)?;
        let Reply::Launched(terminal) = reply else {
            panic!("unexpected launch reply");
        };
        Ok(*terminal)
    }

    fn launch_request(
        preview: bool,
        key: Option<SessionKey>,
        only_if_empty: bool,
        observe_existing: bool,
    ) -> io::Result<Request> {
        Ok(Request::Launch {
            command: Box::new(Launch::from(&LaunchCommand {
                executable: "/bin/sleep".into(),
                cwd: std::env::current_dir()?,
                args: vec!["60".into()],
                env: Vec::new(),
            })),
            key,
            title: "fixture".into(),
            size: (20, 80),
            preview,
            only_if_empty,
            observe_existing,
        })
    }

    fn register(host: &mut Host, client: u64, payload: &str) -> u64 {
        let request = Request::RegisterView(Some(PlatformRegistration::test_raw(1, payload)));
        let Reply::Registered { view: id, .. } = host.request(client, request).unwrap() else {
            panic!("view did not register");
        };
        id
    }

    #[test]
    fn session_window_pipeline_requires_final_revalidation() {
        for still_valid in [true, false] {
            let (client, mut server) = UnixStream::pair().unwrap();
            let thread = std::thread::spawn(move || {
                assert!(matches!(
                    receive::<Request>(&mut server, MAX_REQUEST).unwrap(),
                    Request::Hello(_)
                ));
                send(&mut server, &Reply::Ok, MAX_REPLY).unwrap();
                assert!(matches!(
                    receive::<Request>(&mut server, MAX_REQUEST).unwrap(),
                    Request::FindSessionWindow(_)
                ));
                let destination = Destination {
                    view: 1,
                    terminal: 2,
                    key: Some(session_key("known")),
                    platform: Some(PlatformRegistration::test_raw(2, "fixture")),
                    display_generation: 3,
                    conversation_revision: 4,
                    control: 5,
                };
                send(
                    &mut server,
                    &Reply::SessionWindow(SessionWindowLookup::Found(Box::new(destination))),
                    MAX_REPLY,
                )
                .unwrap();
                assert!(matches!(
                    receive::<Request>(&mut server, MAX_REQUEST).unwrap(),
                    Request::RevalidateSessionWindow(_, _)
                ));
                send(&mut server, &Reply::Validated(still_valid), MAX_REPLY).unwrap();
            });
            let report = session_window_on_stream(client, "known", |_| {
                Ok(crate::session_focus::VerifiedWindow {
                    instance: "instance".into(),
                    stable_id: "abc".into(),
                    address: "0xabc".into(),
                    pid: 1,
                    pane: None,
                })
            });
            assert_eq!(report.status, if still_valid { "ok" } else { "stale" });
            if still_valid {
                assert_eq!(report.window.unwrap().address, "0xabc");
            }
            thread.join().unwrap();
        }
    }

    #[test]
    fn session_window_lookup_revalidates_controller_and_detects_ambiguity() {
        let mut host = host_with_clients();
        let key = session_key("unique-session");
        assert!(matches!(
            host.find_session_window("unique-session"),
            SessionWindowLookup::Missing
        ));
        let terminal = launch_with_policy(&mut host, 1, false, Some(key.clone()), false).unwrap();
        register(&mut host, 1, "{}");
        publish(&mut host, 1, Some(terminal.id));
        let SessionWindowLookup::Found(destination) = host.find_session_window("unique-session")
        else {
            panic!("missing controller");
        };
        assert!(matches!(
            host.request(
                2,
                Request::RevalidateSessionWindow("unique-session".into(), (*destination).clone())
            )
            .unwrap(),
            Reply::Validated(true)
        ));
        publish(&mut host, 1, None);
        assert!(matches!(
            host.request(
                2,
                Request::RevalidateSessionWindow("unique-session".into(), *destination)
            )
            .unwrap(),
            Reply::Validated(false)
        ));
        assert!(matches!(
            host.find_session_window("unique-session"),
            SessionWindowLookup::Stale
        ));
        let mut duplicate = key;
        duplicate.source_id = SourceId("other-source".into());
        launch_with_policy(&mut host, 2, false, Some(duplicate), false).unwrap();
        assert!(matches!(
            host.find_session_window("unique-session"),
            SessionWindowLookup::Ambiguous
        ));
    }

    #[test]
    fn folder_lookup_requires_one_connected_window_in_the_instance() {
        let mut host = host_with_clients();
        let registration = |instance: &str| {
            serde_json::json!({"version":1,"window":{"instance":instance,"stable_id":"abc"}})
                .to_string()
        };
        let query = |host: &mut Host| match host
            .request(
                1,
                Request::ViewFolder {
                    instance: "one".into(),
                    window: "abc".into(),
                },
            )
            .unwrap()
        {
            Reply::Folder(folder) => folder,
            _ => panic!("unexpected reply"),
        };
        let folder = Some(OsPath::from(Path::new("/project with spaces/subdir")));
        register(&mut host, 1, &registration("one"));
        host.request(
            1,
            Request::PublishDisplay(Box::new(ViewDisplay {
                folder: folder.clone(),
                ..Default::default()
            })),
        )
        .unwrap();
        register(&mut host, 2, &registration("two"));
        assert_eq!(query(&mut host), folder);
        register(&mut host, 2, &registration("one"));
        assert_eq!(query(&mut host), None);
        host.event(Event::Disconnected(2));
        assert_eq!(query(&mut host), folder);
    }

    fn lookup(host: &mut Host, client: u64, terminal: u64) -> DestinationLookup {
        let Reply::Destination(destination) = host
            .request(client, Request::LookupDestination(terminal))
            .unwrap()
        else {
            panic!("unexpected destination reply");
        };
        destination
    }

    fn publish(host: &mut Host, client: u64, id: Option<u64>) {
        assert!(matches!(
            host.request(
                client,
                Request::PublishDisplay(Box::new(ViewDisplay {
                    terminal: id,
                    ..Default::default()
                }))
            )
            .unwrap(),
            Reply::Published(_)
        ));
    }

    fn valid(host: &mut Host, client: u64, destination: &Destination) -> bool {
        let Reply::Validated(valid) = host
            .request(client, Request::RevalidateDestination(destination.clone()))
            .unwrap()
        else {
            panic!("unexpected validation reply");
        };
        valid
    }

    fn session_key(native_id: &str) -> SessionKey {
        SessionKey {
            provider: crate::domain::ProviderId("codex".into()),
            source_id: crate::domain::SourceId("source".into()),
            native_id: native_id.into(),
        }
    }

    fn watch_view(host: &mut Host, client: u64, channel: u64) -> UnixStream {
        let (writer, reader) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let (reply, received) = mpsc::channel();
        host.event(Event::NotificationChannel(channel, writer, reply));
        received.recv().unwrap();
        host.request(client, Request::WatchDisplays(channel))
            .unwrap();
        reader
    }

    fn workspace_handoff(selected: SessionKey) -> WorkspaceHandoff {
        WorkspaceHandoff {
            row: WorkspaceRow::Session,
            tab: WorkspaceTab::Sessions,
            tree_over_git: false,
            git_row: None,
            search_control: None,
            search_selected: None,
            actions_focused: false,
            git_inspection: None,
            active_sessions: false,
            selected,
            search_query: "match this".into(),
            global_search: false,
            #[cfg(windows)]
            selected_folder: Some(Path::new(r"C:\folder\folder name").into()),
            #[cfg(unix)]
            selected_folder: Some(Path::new(std::ffi::OsStr::from_bytes(b"/folder/\xff")).into()),
            deep_search: true,
            include_archived: true,
        }
    }

    #[test]
    fn existing_workspace_handoffs_default_to_search() {
        let expected = workspace_handoff(session_key("older-client"));
        let mut wire = serde_json::to_value(&expected).unwrap();
        wire.as_object_mut().unwrap().remove("active_sessions");
        assert_eq!(
            serde_json::from_value::<WorkspaceHandoff>(wire).unwrap(),
            expected
        );
    }

    fn send_workspace(
        host: &mut Host,
        source: u64,
        destination: &Destination,
        handoff: &WorkspaceHandoff,
    ) -> bool {
        let request = Request::HandoffWorkspace {
            destination: destination.clone(),
            handoff: Box::new(handoff.clone()),
        };
        let wire = serde_json::to_vec(&request).unwrap();
        let Reply::Validated(result) = host
            .request(source, serde_json::from_slice(&wire).unwrap())
            .unwrap()
        else {
            panic!("unexpected workspace handoff reply");
        };
        result
    }

    #[test]
    fn review_follows_publishing_view_lifetime() {
        let mut host = host_with_clients();
        register(&mut host, 1, "{}");
        let review = ActiveReview {
            key: session_key("owner"),
            pid: 42,
        };
        let poll = |host: &mut Host, client| {
            let reply = host
                .request(
                    client,
                    Request::Poll {
                        preview: false,
                        active: None,
                        cursor: None,
                        rows: Vec::new(),
                        exits: 0,
                        swap_epoch: 0,
                        graphics: false,
                    },
                )
                .unwrap();
            let wire = serde_json::to_vec(&reply).unwrap();
            let Reply::Poll { reviews, .. } = serde_json::from_slice(&wire).unwrap() else {
                panic!("unexpected poll reply");
            };
            reviews
        };
        for _ in 0..2 {
            host.request(
                1,
                Request::PublishDisplay(Box::new(ViewDisplay {
                    review: Some(review.clone()),
                    ..Default::default()
                })),
            )
            .unwrap();
            assert!(poll(&mut host, 1).is_empty());
            assert_eq!(poll(&mut host, 2), std::slice::from_ref(&review));
            publish(&mut host, 1, None);
            assert!(poll(&mut host, 2).is_empty());
        }
        host.request(
            1,
            Request::PublishDisplay(Box::new(ViewDisplay {
                review: Some(review),
                ..Default::default()
            })),
        )
        .unwrap();
        host.event(Event::Disconnected(1));
        assert!(poll(&mut host, 2).is_empty());
    }

    fn poll_workspace(
        host: &mut Host,
        client: u64,
        active: Option<u64>,
        preview: bool,
    ) -> Option<WorkspaceHandoff> {
        let reply = host
            .request(
                client,
                Request::Poll {
                    preview,
                    active,
                    cursor: None,
                    rows: Vec::new(),
                    exits: 0,
                    swap_epoch: 0,
                    graphics: false,
                },
            )
            .unwrap();
        let wire = serde_json::to_vec(&reply).unwrap();
        let Reply::Poll { workspace, .. } = serde_json::from_slice(&wire).unwrap() else {
            panic!("unexpected workspace poll reply");
        };
        workspace.map(|handoff| *handoff)
    }

    fn size(host: &Host, client: u64, id: u64) -> (u16, u16) {
        let display = host
            .manager
            .host_display(client, false, id, None, &[], false)
            .unwrap();
        let mut parser = vt100::Parser::default();
        parser.apply_view(display.screen);
        parser.screen().size()
    }

    #[test]
    fn output_wake_coalesces_and_rearms_before_drain() {
        let (sender, events) = mpsc::sync_channel(1);
        let wake = OutputWake {
            pending: Arc::new(AtomicBool::new(false)),
            sender,
        };
        wake.signal();
        wake.signal();
        assert!(matches!(events.try_recv(), Ok(Event::OutputReady)));
        assert!(events.try_recv().is_err());
        wake.pending.store(false, Ordering::Release);
        wake.signal();
        assert!(matches!(events.try_recv(), Ok(Event::OutputReady)));
    }

    #[test]
    fn lost_notification_is_reported_once_and_leaves_command_socket_online() {
        let (command, _command_peer) = UnixStream::pair().unwrap();
        let (notification, mut publisher) = UnixStream::pair().unwrap();
        notification.set_nonblocking(true).unwrap();
        let mut client = Client {
            stream: Some(command),
            notifications: Some(notification),
            startup_error: None,
        };

        assert!(client.take_display_notification() == DisplayNotice::Idle);
        publisher.write_all(&[1]).unwrap();
        assert!(client.take_display_notification() == DisplayNotice::Ready);
        drop(publisher);
        assert!(client.take_display_notification() == DisplayNotice::Lost);
        assert!(client.notification_fd().is_none());
        assert!(client.take_display_notification() == DisplayNotice::Idle);
        assert!(client.online());
    }

    #[tokio::test]
    async fn watched_display_notifies_once_per_poll_and_on_exit() {
        let mut host = host_with_clients();
        let terminal = launch(&mut host, 1, false).unwrap();
        let (writer, mut reader) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let (reply, received) = mpsc::channel();
        host.event(Event::NotificationChannel(3, writer, reply));
        assert!(matches!(
            received.recv().unwrap(),
            Reply::NotificationChannel(3)
        ));
        host.request(1, Request::WatchDisplays(3)).unwrap();
        let poll = || Request::Poll {
            preview: false,
            active: Some(terminal.id),
            cursor: None,
            rows: Vec::new(),
            exits: 0,
            swap_epoch: 0,
            graphics: false,
        };
        host.request(1, poll()).unwrap();
        host.notify_displays();
        let mut bytes = [0; 4];
        assert_eq!(
            reader.read(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let resize = |rows| Request::Resize(terminal.id, terminal.control.unwrap(), (rows, 80));
        host.request(1, resize(21)).unwrap();
        host.notify_displays();
        host.request(1, resize(22)).unwrap();
        host.notify_displays();
        assert_eq!(reader.read(&mut bytes).unwrap(), 1);
        host.request(1, poll()).unwrap();
        host.manager.shutdown().await;
        host.notify_displays();
        assert_eq!(reader.read(&mut bytes).unwrap(), 1);
    }

    pub(crate) fn with_test_views(
        test: impl FnOnce(Manager, Manager, std::thread::JoinHandle<()>),
    ) {
        with_test_connections(|[(first, first_worker), (second, second_worker)]| {
            test(first, second, first_worker);
            second_worker.join().unwrap();
        });
    }

    pub(crate) fn with_test_connections<const N: usize>(
        test: impl FnOnce([(Manager, std::thread::JoinHandle<()>); N]),
    ) {
        let (events, received) = mpsc::sync_channel(MAX_CLIENTS);
        let host = std::thread::spawn(move || {
            let mut host = Host {
                clients: (1..=N as u64)
                    .map(|id| (id, ClientState::default()))
                    .collect(),
                ..Host::default()
            };
            while let Ok(event) = received.recv() {
                host.tick();
                host.event(event);
            }
        });
        let participants = std::array::from_fn(|index| {
            let id = index as u64 + 1;
            let (mut stream, peer) = UnixStream::pair().unwrap();
            stream.set_read_timeout(Some(DEADLINE)).unwrap();
            let events = events.clone();
            let worker = std::thread::spawn(move || serve_stream(id, peer, events));
            send(&mut stream, &Request::Hello(VERSION), MAX_REQUEST).unwrap();
            assert!(matches!(
                receive(&mut stream, MAX_REPLY).unwrap(),
                Reply::Ok
            ));
            let client = Client {
                stream: Some(stream),
                notifications: None,
                startup_error: None,
            };
            (
                Manager::connected(Rc::new(RefCell::new(client)), false),
                worker,
            )
        });
        drop(events);
        test(participants);
        host.join().unwrap();
    }

    #[test]
    fn session_row_indicator_refreshes_against_legacy_v7_poll_replies() {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        let server = std::thread::spawn(move || {
            let mut host = host_with_clients();
            register(&mut host, 1, "{}");
            let terminal = launch(&mut host, 1, false).unwrap();
            let id = terminal.id;
            // An explicit empty result must require no destination lookups.
            // Legacy replies omit the field, even when another view is focusable.
            for (legacy, displayed) in [(false, false), (true, true), (true, false)] {
                publish(&mut host, 1, displayed.then_some(id));
                let request = receive(&mut peer, MAX_REQUEST).unwrap();
                assert!(matches!(request, Request::Poll { .. }));
                let mut reply = serde_json::to_value(host.request(2, request).unwrap()).unwrap();
                let poll = reply["Poll"].as_object_mut().unwrap();
                if legacy {
                    poll.remove("focus_elsewhere");
                } else {
                    assert_eq!(poll["focus_elsewhere"], serde_json::json!([]));
                }
                send(&mut peer, &reply, MAX_REPLY).unwrap();
                if legacy {
                    let request = receive(&mut peer, MAX_REQUEST).unwrap();
                    assert!(
                        matches!(request, Request::LookupDestination(terminal) if terminal == id)
                    );
                    send(&mut peer, &host.request(2, request).unwrap(), MAX_REPLY).unwrap();
                }
            }
        });
        let client = Client {
            stream: Some(stream),
            notifications: None,
            startup_error: None,
        };
        let mut manager = Manager::connected(Rc::new(RefCell::new(client)), false);
        for (expected, wait_for_refresh) in [(false, false), (true, false), (false, true)] {
            if wait_for_refresh {
                std::thread::sleep(Duration::from_millis(510));
            }
            manager.wake_display_poll();
            assert!(manager.poll().0);
            let id = manager.open_terminals().next().unwrap().id;
            assert_eq!(
                manager.terminal_location(id) == crate::inline_terminal::SessionLocation::Elsewhere,
                expected
            );
        }
        server.join().unwrap();
    }

    #[test]
    fn registry_lifetime_follows_the_command_connections() {
        with_test_views(|mut first, mut second, first_worker| {
            let first_view = first
                .register_view(Some(PlatformRegistration::test_raw(1, "{}")))
                .unwrap();
            assert_ne!(first_view, second.register_view(None).unwrap());

            assert_eq!(
                first
                    .launch_for_navigation(
                        &LaunchCommand {
                            executable: "/bin/sleep".into(),
                            cwd: std::env::current_dir().unwrap(),
                            args: vec!["60".into()],
                            env: Vec::new(),
                        },
                        Some(session_key("wire")),
                        "fixture".into(),
                        false
                    )
                    .unwrap(),
                None,
            );
            let terminal = first.active.unwrap();
            first.publish_display(Some(terminal)).unwrap();
            let Some(destination) = second
                .open_existing(NavigationTarget::new(terminal, None), false)
                .unwrap()
            else {
                panic!("expected a wire destination");
            };
            assert_eq!(destination.view, first_view);
            assert!(second.revalidate_destination(destination.clone()).unwrap());
            let handoff = workspace_handoff(session_key("wire"));
            assert!(
                second
                    .send_workspace_handoff(destination.clone(), handoff.clone())
                    .unwrap()
            );
            first.poll();
            assert_eq!(first.pending_workspace_handoff(), Some(&handoff));
            first.poll();
            assert_eq!(first.take_workspace_handoff(), Some(handoff));
            assert_eq!(first.take_workspace_handoff(), None);
            second.wake_display_poll();
            second.poll();
            assert_eq!(
                second.terminal_location(terminal),
                crate::inline_terminal::SessionLocation::Elsewhere
            );
            drop(first);
            first_worker.join().unwrap();
            second.wake_display_poll();
            assert!(second.poll().0);
            assert_eq!(
                second.terminal_location(terminal),
                crate::inline_terminal::SessionLocation::Unmarked
            );
            assert_eq!(
                second.destination(terminal).unwrap(),
                DestinationLookup::Absent
            );
            assert!(!second.revalidate_destination(destination).unwrap());
            assert_eq!(
                second
                    .open_existing(NavigationTarget::new(terminal, None), false)
                    .unwrap(),
                None
            );
            assert_eq!(second.active, Some(terminal));
        });
    }

    #[test]
    fn swap_rejects_stale_source_destination_and_competing_requests_without_half_transfers() {
        let mut host = host_with_clients();
        register(&mut host, 1, "{}");
        register(&mut host, 2, "{}");
        let a = launch_with_policy(&mut host, 1, false, Some(session_key("a")), false).unwrap();
        let b = launch_with_policy(&mut host, 2, false, Some(session_key("b")), false).unwrap();
        publish(&mut host, 1, Some(a.id));
        publish(&mut host, 2, Some(b.id));
        let destination = host.destination(b.id).unwrap();
        let source_for = |host: &Host, client: u64, terminal: &Terminal| SwapSource {
            generation: host.clients[&client].view.as_ref().unwrap().generation,
            session: Some((terminal.id, terminal.control.unwrap())),
        };
        let stale_source = source_for(&host, 1, &a);
        publish(&mut host, 1, None);
        publish(&mut host, 1, Some(a.id));
        assert!(host.swap(1, stale_source, 0, &destination).is_err());
        let current_source = source_for(&host, 1, &a);
        publish(&mut host, 2, None);
        publish(&mut host, 2, Some(b.id));
        assert!(host.swap(1, current_source, 0, &destination).is_err());
        assert_eq!(host.manager.host_session_controller(a.id).unwrap().0, 1);
        assert_eq!(host.manager.host_session_controller(b.id).unwrap().0, 2);

        let reverse_destination = host.destination(a.id).unwrap();
        let reverse_source = source_for(&host, 2, &b);
        let destination = host.destination(b.id).unwrap();
        assert!(host.swap(1, current_source, 0, &destination).is_ok());
        assert!(
            host.swap(2, reverse_source, 0, &reverse_destination)
                .is_err()
        );
        assert_eq!(host.manager.host_session_controller(a.id).unwrap().0, 2);
        assert_eq!(host.manager.host_session_controller(b.id).unwrap().0, 1);
        assert!(matches!(
            host.request(
                2,
                Request::PublishDisplay(Box::new(ViewDisplay {
                    terminal: Some(b.id),
                    ..Default::default()
                }))
            )
            .unwrap(),
            Reply::Validated(false)
        ));
        assert!(matches!(
            host.request(2, Request::BeginStop(0, session_key("b")))
                .unwrap(),
            Reply::Validated(false)
        ));
        assert!(host.request(2, Request::Attach(b.id)).is_err());
        assert_eq!(
            host.clients[&2].view.as_ref().unwrap().display.terminal,
            Some(a.id)
        );

        // Commands from the old frame carry the controller token it held.
        assert_eq!(size(&host, 2, a.id), (20, 80));
        host.request(1, Request::Resize(a.id, a.control.unwrap(), (5, 12)))
            .unwrap();
        assert_eq!(size(&host, 2, a.id), (20, 80));
        let new_token = host.manager.host_session_controller(a.id).unwrap().1;
        host.request(2, Request::Resize(a.id, new_token, (10, 48)))
            .unwrap();
        assert_eq!(size(&host, 2, a.id), (10, 48));
    }

    #[test]
    fn swap_notifies_an_empty_view_and_invalidates_disconnected_destinations() {
        let mut host = host_with_clients();
        register(&mut host, 1, "{}");
        register(&mut host, 2, "{}");
        let terminal = launch(&mut host, 2, false).unwrap();
        publish(&mut host, 2, Some(terminal.id));
        let destination = host.destination(terminal.id).unwrap();
        let source = SwapSource {
            generation: host.clients[&1].view.as_ref().unwrap().generation,
            session: None,
        };
        let (writer, mut reader) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let (reply, received) = mpsc::channel();
        host.event(Event::NotificationChannel(3, writer, reply));
        received.recv().unwrap();
        host.request(1, Request::WatchDisplays(3)).unwrap();
        host.swap(1, source, 0, &destination).unwrap();
        host.notify_displays();
        let mut bytes = [0; 2];
        assert_eq!(reader.read(&mut bytes).unwrap(), 1);
        host.notify_displays();
        assert!(reader.read(&mut bytes).is_err());
        assert_eq!(
            host.manager.host_session_controller(terminal.id).unwrap().0,
            1
        );

        host.event(Event::Disconnected(1));
        assert!(host.swap(2, source, 0, &destination).is_err());
        assert!(host.manager.host_session_controller(terminal.id).is_none());
        assert!(host.manager.host_has_session(terminal.id));
    }

    #[test]
    fn destinations_follow_the_displayed_exact_terminal_and_controller() {
        let mut host = host_with_clients();
        let key = session_key("first");
        let first = launch_with_policy(&mut host, 1, false, Some(key.clone()), false).unwrap();
        let second = launch(&mut host, 1, false).unwrap();
        assert!(
            host.request(
                1,
                Request::PublishDisplay(Box::new(ViewDisplay {
                    terminal: Some(first.id),
                    ..Default::default()
                }))
            )
            .is_err()
        );
        assert_ne!(register(&mut host, 1, "{}"), register(&mut host, 2, "{}"));
        let oversized = PlatformRegistration::test_raw(1, "é".repeat(2049));
        assert!(
            host.request(1, Request::RegisterView(Some(oversized)))
                .is_err()
        );

        publish(&mut host, 2, Some(first.id)); // A display without control is ineligible.
        assert_eq!(lookup(&mut host, 2, first.id), DestinationLookup::Absent);
        publish(&mut host, 1, Some(first.id));
        assert_eq!(lookup(&mut host, 1, first.id), DestinationLookup::Here);
        let DestinationLookup::Elsewhere(selected) = lookup(&mut host, 2, first.id) else {
            panic!("expected a remote destination");
        };
        assert_eq!(selected.view, 1);
        assert_eq!(selected.terminal, first.id);
        assert_eq!(selected.key, Some(key));
        assert_eq!(
            selected.platform,
            Some(PlatformRegistration::test_raw(1, "{}"))
        );
        assert!(valid(&mut host, 2, &selected));
        assert_eq!(
            host.manager
                .host_session_entry(1, first.id)
                .unwrap()
                .control,
            first.control
        );
        assert_eq!(size(&host, 1, first.id), (20, 80));

        publish(&mut host, 1, Some(u64::MAX));
        assert_eq!(lookup(&mut host, 2, first.id), DestinationLookup::Absent);
        publish(&mut host, 1, Some(second.id));
        assert_eq!(lookup(&mut host, 2, first.id), DestinationLookup::Absent);
        assert!(!valid(&mut host, 2, &selected));
        publish(&mut host, 1, Some(first.id));
        assert!(!valid(&mut host, 2, &selected)); // A switch away and back still invalidates.
        let DestinationLookup::Elsewhere(selected) = lookup(&mut host, 2, first.id) else {
            panic!("expected a refreshed destination");
        };
        host.request(1, Request::RegisterView(None)).unwrap();
        assert!(!valid(&mut host, 2, &selected));
        assert!(matches!(
            lookup(&mut host, 2, first.id),
            DestinationLookup::Elsewhere(Destination { platform: None, .. })
        ));
        let Reply::Attached(_) = host.request(2, Request::Attach(first.id)).unwrap() else {
            panic!("control transfer failed");
        };
        let DestinationLookup::Elsewhere(selected) = lookup(&mut host, 1, first.id) else {
            panic!("expected the new controller");
        };
        assert_eq!(selected.view, 2);
        host.event(Event::Disconnected(2));
        assert_eq!(lookup(&mut host, 1, first.id), DestinationLookup::Absent);
        assert!(!valid(&mut host, 1, &selected));
        assert!(
            host.request(2, Request::PublishDisplay(Box::default()))
                .is_err()
        );
    }

    #[test]
    fn workspace_handoff_wakes_only_the_controlling_view_and_delivers_once() {
        let mut host = host_with_clients();
        register(&mut host, 1, "{}");
        register(&mut host, 2, "{}");
        let selected = session_key("selected");
        let terminal =
            launch_with_policy(&mut host, 2, false, Some(selected.clone()), false).unwrap();
        publish(&mut host, 2, Some(terminal.id));
        let mut source_notice = watch_view(&mut host, 1, 3);
        let mut destination_notice = watch_view(&mut host, 2, 4);
        let destination = host.destination(terminal.id).unwrap();
        let handoff = workspace_handoff(selected);

        assert!(send_workspace(&mut host, 1, &destination, &handoff));
        assert!(!send_workspace(&mut host, 1, &destination, &handoff));
        host.notify_displays();
        let mut bytes = [0; 2];
        assert_eq!(destination_notice.read(&mut bytes).unwrap(), 1);
        assert_eq!(
            source_notice.read(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(poll_workspace(&mut host, 1, None, false), None);
        assert_eq!(poll_workspace(&mut host, 2, None, true), None);
        host.notify_displays();
        assert_eq!(
            destination_notice.read(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(
            poll_workspace(&mut host, 2, Some(terminal.id), false),
            Some(handoff.clone())
        );
        assert_eq!(poll_workspace(&mut host, 2, Some(terminal.id), false), None);

        assert!(send_workspace(&mut host, 1, &destination, &handoff));
        host.notify_displays();
        assert_eq!(destination_notice.read(&mut bytes).unwrap(), 1);
        assert_eq!(host.destination(terminal.id), Some(destination));
    }

    #[test]
    fn workspace_handoff_rejects_wrong_session_and_stale_display_or_control() {
        let mut host = host_with_clients();
        register(&mut host, 1, "{}");
        register(&mut host, 2, "{}");
        let selected = session_key("selected");
        let terminal =
            launch_with_policy(&mut host, 2, false, Some(selected.clone()), false).unwrap();
        publish(&mut host, 2, Some(terminal.id));
        let original = host.destination(terminal.id).unwrap();
        let handoff = workspace_handoff(selected);
        let wrong_session = workspace_handoff(session_key("other-session"));

        assert!(!send_workspace(&mut host, 1, &original, &wrong_session));
        assert!(!send_workspace(&mut host, 2, &original, &handoff));
        assert!(send_workspace(&mut host, 1, &original, &handoff));
        publish(&mut host, 2, None);
        publish(&mut host, 2, Some(terminal.id));
        assert_eq!(poll_workspace(&mut host, 2, Some(terminal.id), false), None);
        assert!(!send_workspace(&mut host, 1, &original, &handoff));

        let fresh = host.destination(terminal.id).unwrap();
        assert!(send_workspace(&mut host, 1, &fresh, &handoff));
        let Reply::Attached(_) = host.request(1, Request::Attach(terminal.id)).unwrap() else {
            panic!("control transfer failed");
        };
        assert_eq!(poll_workspace(&mut host, 2, Some(terminal.id), false), None);
        assert!(!send_workspace(&mut host, 1, &fresh, &handoff));
    }

    #[test]
    fn legacy_title_navigation_checks_session_source_and_host_revision() {
        let mut host = host_with_clients();
        register(&mut host, 1, "{}");
        register(&mut host, 2, "{}");
        let home = Path::new("/legacy-codex-fixture");
        let provider = crate::domain::ProviderId("codex".into());
        let source_id = crate::config::source_id(&provider, home);
        let key = |native_id: &str| SessionKey {
            provider: provider.clone(),
            source_id: source_id.clone(),
            native_id: native_id.into(),
        };
        let original = key("01a20206-cc1c-7902-b7de-aaaaa1234567");
        let switched = key("01a20206-cc1c-7902-b7de-bbbbb1234567");
        let script = format!(
            "stty -echo; printf '\\033]0;{original}...\\007'; read -r _; \
             printf '\\033]0;{switched}...\\007'; read -r _; \
             printf '\\033]0;{original}...\\007'; read -r _",
            original = &original.native_id[..29],
            switched = &switched.native_id[..29],
        );
        let Reply::Launched(terminal) = host
            .request(
                1,
                Request::Launch {
                    command: Box::new(Launch::from(&LaunchCommand {
                        executable: "/bin/sh".into(),
                        cwd: std::env::current_dir().unwrap(),
                        args: vec![
                            "-c".into(),
                            script.into(),
                            "-c".into(),
                            crate::providers::codex::SESSION_ID_TITLE.into(),
                        ],
                        env: vec![("CODEX_HOME".into(), home.as_os_str().into())],
                    })),
                    key: None,
                    title: "legacy title fixture".into(),
                    size: (20, 80),
                    preview: false,
                    only_if_empty: false,
                    observe_existing: false,
                },
            )
            .unwrap()
        else {
            panic!("fixture terminal did not launch");
        };
        let id = terminal.id;
        let wait_for_revision = |host: &mut Host, revision| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while host.manager.host_conversation_revision(id) != Some(revision) {
                host.tick();
                assert!(Instant::now() < deadline, "title revision not observed");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let open = |key: &SessionKey| Request::OpenExisting {
            target: NavigationTarget::new(id, Some(key)),
            fallback: false,
        };
        wait_for_revision(&mut host, 1);
        publish(&mut host, 1, Some(id));
        let Reply::Destination(DestinationLookup::Elsewhere(selected)) =
            host.request(2, open(&original)).unwrap()
        else {
            panic!("shortened title did not resolve to the selected session");
        };
        assert!(selected.key.is_none());
        assert!(host.manager.host_check_conversation(id, &original).is_err());
        assert!(matches!(
            host.request(1, open(&original)).unwrap(),
            Reply::Launched(opened) if opened.id == id && opened.control == terminal.control
        ));
        let mut different_home = original.clone();
        different_home.source_id =
            crate::config::source_id(&provider, Path::new("/another-codex-fixture"));
        let mut different_provider = original.clone();
        different_provider.provider = crate::domain::ProviderId("other".into());
        let incomplete = key(&original.native_id[..29]);
        for rejected in [&switched, &different_home, &different_provider, &incomplete] {
            assert!(host.request(2, open(rejected)).is_err());
        }
        let target = selected.navigation_target();
        assert!(matches!(
            host.request(2, Request::Spectate(target.clone())).unwrap(),
            Reply::Launched(opened) if opened.id == id && opened.control.is_none()
        ));

        let advance = |host: &mut Host| {
            host.request(
                1,
                Request::Input(id, terminal.control.unwrap(), b"\n".to_vec()),
            )
            .unwrap();
        };
        advance(&mut host);
        wait_for_revision(&mut host, 2);
        assert!(!valid(&mut host, 2, &selected));
        assert!(host.request(2, open(&original)).is_err());
        assert!(matches!(
            host.request(2, open(&switched)).unwrap(),
            Reply::Destination(DestinationLookup::Elsewhere(_))
        ));
        assert!(host.request(2, Request::Spectate(target.clone())).is_err());

        advance(&mut host);
        wait_for_revision(&mut host, 3);
        assert!(!valid(&mut host, 2, &selected));
        publish(&mut host, 1, None);
        assert!(
            host.request(
                2,
                Request::OpenExisting {
                    target,
                    fallback: true
                }
            )
            .is_err()
        );
        assert!(matches!(
            host.request(2, open(&original)).unwrap(),
            Reply::Launched(opened) if opened.id == id && opened.control.is_some()
        ));
    }

    #[test]
    fn navigation_launch_observes_a_concurrent_winner_before_guarded_open() {
        let mut host = host_with_clients();
        register(&mut host, 1, "{}");
        register(&mut host, 2, "{}");
        let key = session_key("race");
        let first = launch_with_policy(&mut host, 1, false, Some(key.clone()), true).unwrap();

        // Even before the winning client publishes, a racing launch leaves the PTY alone.
        for (key, only_if_empty) in [(Some(key), false), (None, true)] {
            let request = launch_request(false, key, only_if_empty, true).unwrap();
            assert!(
                matches!(host.request(2, request).unwrap(), Reply::Existing(id) if id == first.id)
            );
        }
        publish(&mut host, 1, Some(first.id));
        let open = |fallback| Request::OpenExisting {
            target: NavigationTarget::new(first.id, None),
            fallback,
        };
        assert!(matches!(host.request(2, open(false)).unwrap(),
            Reply::Destination(DestinationLookup::Elsewhere(destination)) if destination.view == 1));
        assert!(matches!(host.request(1, open(false)).unwrap(),
            Reply::Launched(terminal) if terminal.control == first.control));
        assert!(matches!(host.request(2, open(true)).unwrap(),
            Reply::Launched(terminal) if terminal.control.is_none()));
        assert_eq!(
            host.manager
                .host_session_entry(1, first.id)
                .unwrap()
                .control,
            first.control
        );
        assert_eq!(size(&host, 1, first.id), (20, 80));

        publish(&mut host, 1, None);
        assert!(matches!(host.request(2, open(true)).unwrap(),
            Reply::Launched(terminal) if terminal.id == first.id && terminal.control.is_some()));
        assert_eq!(host.manager.host_catalog(2, false).len(), 1);
    }

    #[test]
    fn simultaneous_folder_entry_reuses_the_terminal_and_explicit_creation_still_works() {
        let mut host = host_with_clients();
        let first = launch_with_policy(&mut host, 1, false, None, true).unwrap();
        let second = launch_with_policy(&mut host, 2, false, None, true).unwrap();
        assert_eq!(first.id, second.id);
        assert_ne!(first.control, second.control);
        assert_eq!(host.manager.host_catalog(2, false).len(), 1);
        assert_ne!(launch(&mut host, 2, false).unwrap().id, first.id);
        assert!(launch_with_policy(&mut host, 1, false, None, true).is_err());
        assert_eq!(host.manager.host_catalog(2, false).len(), 2);
    }

    #[test]
    fn resuming_the_same_key_reuses_the_pty_and_respects_closing() {
        let mut host = host_with_clients();
        let key = SessionKey {
            provider: crate::domain::ProviderId("codex".into()),
            source_id: crate::domain::SourceId("source".into()),
            native_id: "session".into(),
        };
        let first = launch_with_policy(&mut host, 1, false, Some(key.clone()), false).unwrap();
        assert!(launch_with_policy(&mut host, 2, true, Some(key.clone()), false).is_err());
        let second = launch_with_policy(&mut host, 2, false, Some(key.clone()), false).unwrap();
        assert_eq!(first.id, second.id);
        host.request(2, Request::Stop(second.id)).unwrap();
        assert!(launch_with_policy(&mut host, 1, false, Some(key), false).is_err());
        assert_eq!(host.manager.host_catalog(1, false).len(), 1);
    }

    #[test]
    fn stale_resize_cannot_override_control_even_after_reattachment() {
        let mut host = host_with_clients();
        let terminal = launch(&mut host, 1, false).unwrap();
        let old = terminal.control.unwrap();
        let Reply::Attached(new) = host.request(2, Request::Attach(terminal.id)).unwrap() else {
            panic!("attach failed");
        };
        host.request(2, Request::Resize(terminal.id, new, (30, 100)))
            .unwrap();
        host.request(1, Request::Resize(terminal.id, old, (10, 40)))
            .unwrap();
        assert_eq!(size(&host, 1, terminal.id), (30, 100));

        host.event(Event::Disconnected(2));
        assert!(host.manager.host_catalog(1, false)[0].control.is_none());
        host.request(1, Request::Attach(terminal.id)).unwrap();
        host.request(1, Request::Resize(terminal.id, old, (10, 40)))
            .unwrap();
        assert_eq!(size(&host, 1, terminal.id), (30, 100));
    }

    #[test]
    fn previews_promote_in_place_and_shared_launches_respect_reservations() {
        let mut host = host_with_clients();
        let cwd = std::env::current_dir().unwrap();
        let target = Target::worktree(&cwd);
        host.request(1, Request::Reserve(target.clone())).unwrap();
        assert!(launch(&mut host, 2, false).is_err());
        host.request(1, Request::Release).unwrap();

        let preview = launch(&mut host, 1, true).unwrap();
        assert_eq!(host.manager.host_catalog(1, true)[0].id, preview.id);
        assert!(host.manager.host_catalog(2, true).is_empty());
        assert!(host.manager.host_catalog(2, false).is_empty());
        assert!(host.request(2, Request::Attach(preview.id)).is_err());
        host.request(1, Request::Promote(preview.id)).unwrap();
        assert_eq!(host.manager.host_catalog(2, false)[0].id, preview.id);
        host.event(Event::Disconnected(1));

        assert!(host.request(2, Request::Reserve(target.clone())).is_err());
        let Reply::Reviewed { changed, terminals } = host
            .request(2, Request::CloseReviewed(target, Vec::new()))
            .unwrap()
        else {
            panic!("expected a reviewed terminal list");
        };
        assert!(changed);
        assert_eq!(terminals[0].id, preview.id);
        assert!(!host.manager.host_catalog(2, false)[0].closing);
    }
}
