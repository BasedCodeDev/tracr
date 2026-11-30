//! Same-user IPC for the PTYs that outlive a Tracr window.
use crate::{
    domain::{LaunchCommand, RuntimeStatus, SessionKey},
    inline_terminal::{DiscardTerminal, ExitNotice, Manager},
    terminal_input::Modes,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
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

pub(crate) const VERSION: u16 = 4;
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

impl From<&Path> for OsPath {
    fn from(path: &Path) -> Self {
        Self(path.as_os_str().as_bytes().to_vec())
    }
}

impl OsPath {
    pub(crate) fn path(&self) -> PathBuf {
        OsString::from_vec(self.0.clone()).into()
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
        let encode = |value: OsString| value.into_vec();
        Self {
            executable: OsPath::from(command.executable.as_path()),
            cwd: OsPath::from(command.cwd.as_path()),
            args: command
                .args
                .iter()
                .map(|arg| arg.as_bytes().to_vec())
                .collect(),
            env: std::env::vars_os()
                .chain(command.env.iter().cloned())
                .map(|(key, value)| (encode(key), encode(value)))
                .collect(),
        }
    }
}

impl From<Launch> for LaunchCommand {
    fn from(command: Launch) -> Self {
        Self {
            executable: command.executable.path(),
            cwd: command.cwd.path(),
            args: command.args.into_iter().map(OsString::from_vec).collect(),
            env: command
                .env
                .into_iter()
                .map(|(key, value)| (OsString::from_vec(key), OsString::from_vec(value)))
                .collect(),
        }
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Terminal {
    pub id: u64,
    pub key: Option<SessionKey>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_thread: Option<crate::inline_terminal::titles::Thread>,
    #[serde(default)]
    pub tracks_title: bool,
    #[serde(default)]
    pub switched_conversation: bool,
    pub folder: OsPath,
    pub preview: bool,
    pub closing: bool,
    pub control: Option<u64>,
    pub backlogged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_activity: Option<RuntimeStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_started_at: Option<u64>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct ViewCursor {
    pub id: u64,
    pub revision: u64,
    pub reset: u64,
    pub history: u64,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Display {
    pub cursor: ViewCursor,
    pub screen: vt100::ScreenView,
    pub modes: Modes,
    pub alternate_scroll: bool,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Request {
    Hello(u16),
    NotificationChannel,
    WatchDisplays(u64),
    Poll {
        preview: bool,
        active: Option<u64>,
        cursor: Option<ViewCursor>,
        rows: Vec<u64>,
        exits: u64,
    },
    Launch {
        command: Box<Launch>,
        key: Option<SessionKey>,
        title: String,
        size: (u16, u16),
        preview: bool,
        only_if_empty: bool,
    },
    Attach(u64),
    Promote(u64),
    Stop(u64),
    Input(u64, u64, Vec<u8>),
    Resize(u64, u64, (u16, u16)),
    Focus(u64, u64, bool),
    CloseReviewed(Target, Vec<u64>),
    Reserve(Target),
    Release,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Reply {
    Ok,
    NotificationChannel(u64),
    Error(String),
    Poll {
        terminals: Vec<Terminal>,
        display: Option<Box<Display>>,
        exits: Vec<ExitNotice>,
        exit_cursor: u64,
    },
    Launched(Terminal),
    Attached(u64),
    Reviewed {
        changed: bool,
        terminals: Vec<DiscardTerminal>,
    },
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

    pub(crate) fn unavailable_reason(&self) -> Option<&str> {
        (!self.online()).then(|| self.startup_error.as_deref().unwrap_or(DISCONNECTED))
    }

    pub fn online(&self) -> bool {
        self.stream.is_some()
    }

    pub(crate) fn notification_fd(&self) -> Option<RawFd> {
        self.notifications.as_ref().map(AsRawFd::as_raw_fd)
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

struct Runtime {
    directory: File,
}

fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

impl Runtime {
    fn open() -> io::Result<Self> {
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
        match fs::DirBuilder::new().mode(0o700).create(&directory) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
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

fn verify_peer(stream: &UnixStream) -> io::Result<()> {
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
    if size as usize != std::mem::size_of::<libc::ucred>()
        || unsafe { credential.assume_init() }.uid != uid()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Terminal host peer UID mismatch",
        ));
    }
    Ok(())
}

fn spawn() -> io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("--terminal-host-internal")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: the pre-exec closure only calls async-signal-safe setsid.
    unsafe {
        command.pre_exec(|| {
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
    let runtime = Runtime::open()?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(runtime.path("terminals.lock"))?;
    // SAFETY: the file remains open for as long as the host owns the socket.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::WouldBlock {
            Ok(())
        } else {
            Err(error)
        };
    }
    let socket = runtime.socket();
    match fs::symlink_metadata(&socket) {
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
                    host.clients.insert(id, None);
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
struct Host {
    manager: Manager,
    clients: BTreeMap<u64, Option<Target>>,
    notifications: BTreeMap<u64, NotificationChannel>,
    exit_cursor: u64,
    exits: std::collections::VecDeque<(u64, ExitNotice)>,
}

impl Host {
    fn tick(&mut self) {
        for exit in self.manager.poll().1 {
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
            for (index, panel) in watch.panels.iter_mut().enumerate() {
                let Some(panel) = panel.as_mut() else {
                    continue;
                };
                if panel.notified
                    || panel.revision == self.manager.host_revision(*client, index == 1, panel.id)
                {
                    continue;
                }
                let byte = 1u8;
                // SAFETY: this writes a single byte without blocking the host
                // or allowing a closed notification socket to raise SIGPIPE.
                let result = unsafe {
                    libc::send(
                        channel.stream.as_raw_fd(),
                        (&byte as *const u8).cast(),
                        1,
                        libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                    )
                };
                if result != 1 {
                    match io::Error::last_os_error().kind() {
                        io::ErrorKind::Interrupted => continue,
                        io::ErrorKind::WouldBlock => (),
                        _ => return false,
                    }
                }
                panel.notified = true;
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
            Request::Poll {
                preview,
                active,
                cursor,
                rows,
                exits,
            } => {
                for channel in self.notifications.values_mut() {
                    if let Some((window, watch)) = &mut channel.window
                        && *window == client
                    {
                        watch.panels[usize::from(preview)] = active.map(|id| WatchedDisplay {
                            id,
                            revision: manager.host_revision(client, preview, id),
                            notified: false,
                        });
                    }
                }
                Ok(Reply::Poll {
                    terminals: manager.host_catalog(client, preview),
                    display: active
                        .and_then(|id| manager.host_display(client, preview, id, cursor, &rows))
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
                })
            }
            Request::Launch {
                command,
                key,
                title,
                size,
                preview,
                only_if_empty,
            } => {
                let command = LaunchCommand::from(*command);
                if self
                    .clients
                    .values()
                    .flatten()
                    .any(|target| target.matches(key.as_ref(), &command.cwd))
                {
                    return Err(io::Error::other(
                        "A session or worktree operation is using this folder",
                    ));
                }
                if let Some(terminal) = manager.host_reuse_launch(
                    client,
                    key.as_ref(),
                    &command.cwd,
                    preview,
                    only_if_empty,
                )? {
                    return Ok(Reply::Launched(terminal));
                }
                if !manager.host_can_launch(client, preview) {
                    return Err(io::Error::other("Too many Tracr terminals are open"));
                }
                manager
                    .host_launch(client, &command, key, title, size, preview)
                    .map(Reply::Launched)
            }
            Request::Attach(id) => manager.host_attach(client, id).map(Reply::Attached),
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
            Request::Resize(id, control, size) => {
                manager.host_resize(client, id, control, size)?;
                Ok(Reply::Ok)
            }
            Request::Focus(id, control, focus) => {
                manager.host_focus(client, id, control, focus)?;
                Ok(Reply::Ok)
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
                    .any(|held| held.as_ref() == Some(&target))
                {
                    return Err(io::Error::other(
                        "Another Tracr window is operating on this target",
                    ));
                }
                let held = self.clients.get_mut(&client).expect("connected client");
                if held.is_some() {
                    return Err(io::Error::other("Tracr is already performing an operation"));
                }
                *held = Some(target);
                Ok(Reply::Ok)
            }
            Request::Release => {
                *self.clients.get_mut(&client).expect("connected client") = None;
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
mod tests {
    use super::*;

    fn host_with_clients() -> Host {
        Host {
            clients: [(1, None), (2, None)].into(),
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
        let reply = host.request(
            client,
            Request::Launch {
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
            },
        )?;
        let Reply::Launched(terminal) = reply else {
            panic!("unexpected launch reply");
        };
        Ok(terminal)
    }

    fn size(host: &Host, client: u64, id: u64) -> (u16, u16) {
        let display = host
            .manager
            .host_display(client, false, id, None, &[])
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
