//! Resolve and activate the local terminal displaying a Tracr view.

use serde::{Deserialize, Serialize};

const MAX_WIRE_PAYLOAD: usize = 4096;

/// Serialized by the terminal host. Only the focus layer interprets its contents.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct PlatformRegistration {
    version: u16,
    payload: String,
}

impl PlatformRegistration {
    pub(crate) fn matches_window(&self, instance: &str, window: &str) -> bool {
        #[cfg(target_os = "linux")]
        {
            recognizes_registration(self) && linux::matches_window(&self.payload, instance, window)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (instance, window);
            false
        }
    }
    /// Apply the existing IPC envelope bounds without probing any platform.
    pub(crate) fn fits_host_wire(&self) -> bool {
        self.version != 0 && self.payload.len() <= MAX_WIRE_PAYLOAD
    }

    #[cfg(test)]
    pub(crate) fn test_raw(version: u16, payload: impl Into<String>) -> Self {
        Self {
            version,
            payload: payload.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum FocusError {
    #[error("this terminal environment cannot be focused")]
    Unsupported,
    #[error("the terminal destination is ambiguous")]
    #[cfg_attr(windows, allow(dead_code))]
    Ambiguous,
    #[error("the terminal destination is no longer available")]
    Stale,
    #[error("the platform did not confirm focus")]
    Platform,
}

trait FocusAdapter {
    fn registration_version(&self) -> u16;
    fn discover(&self) -> Result<String, FocusError>;
    #[cfg(test)]
    fn supports_payload(&self, payload: &str) -> bool;
    fn focus(
        &self,
        payload: &str,
        revalidate: &mut dyn FnMut() -> Result<(), FocusError>,
    ) -> Result<(), FocusError>;
}

#[cfg(target_os = "linux")]
fn native_adapter() -> Option<&'static dyn FocusAdapter> {
    Some(&linux::Adapter)
}

#[cfg(not(target_os = "linux"))]
fn native_adapter() -> Option<&'static dyn FocusAdapter> {
    None
}

fn adapter_for(registration: &PlatformRegistration) -> Option<&'static dyn FocusAdapter> {
    #[cfg(test)]
    if registration.version == test_adapter::Adapter.registration_version() {
        return Some(&test_adapter::Adapter);
    }
    native_adapter().filter(|adapter| registration.version == adapter.registration_version())
}

/// Capture an opaque destination from this TUI's terminal. Call with a live tty.
pub(crate) fn discover_current() -> Result<PlatformRegistration, FocusError> {
    let adapter = native_adapter().ok_or(FocusError::Unsupported)?;
    Ok(PlatformRegistration {
        version: adapter.registration_version(),
        payload: adapter.discover()?,
    })
}

/// A compositor identity verified against a proven-native registration.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct VerifiedWindow {
    pub instance: String,
    pub stable_id: String,
    pub address: String,
    pub pid: u32,
    pub pane: Option<VerifiedPane>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct VerifiedPane {
    pub pane_id: String,
    pub terminal_id: String,
}

pub(crate) fn verified_window(
    _registration: &PlatformRegistration,
) -> Result<VerifiedWindow, FocusError> {
    // There is currently no verifiable native terminal-to-window proof. Do not
    // infer one from a payload version or a compositor window still existing.
    Err(FocusError::Unsupported)
}

/// Check the envelope for Actions. Activation checks the payload when selected.
pub(crate) fn recognizes_registration(registration: &PlatformRegistration) -> bool {
    adapter_for(registration).is_some()
}

/// Check the adapter's schema without contacting the compositor or multiplexer.
#[cfg(test)]
pub(crate) fn supports_registration(registration: &PlatformRegistration) -> bool {
    adapter_for(registration).is_some_and(|adapter| adapter.supports_payload(&registration.payload))
}

/// Revalidate the hosted view immediately before each focus dispatch.
pub(crate) fn focus_if(
    registration: &PlatformRegistration,
    mut revalidate: impl FnMut() -> bool,
) -> Result<(), FocusError> {
    adapter_for(registration)
        .ok_or(FocusError::Unsupported)?
        .focus(&registration.payload, &mut || {
            if revalidate() {
                Ok(())
            } else {
                Err(FocusError::Stale)
            }
        })
}

#[cfg(test)]
pub(crate) mod test_adapter;

/// Best-effort focus for checkout preview process groups.
pub mod preview_focus {
    /// Focus the unique eligible preview window. Run outside the UI thread.
    pub fn focus(pid: u32) -> bool {
        #[cfg(target_os = "linux")]
        {
            super::linux::focus_preview(pid).is_ok()
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = pid;
            false
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::env;
    use std::fs::{self, OpenOptions};
    use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::process::{self, Command};
    use std::thread;
    use std::time::{Duration, Instant};

    use serde::{Deserialize, Serialize, de::DeserializeOwned};
    use serde_json::{Value, json};

    use super::{FocusAdapter, FocusError};

    const REGISTRATION_VERSION: u16 = 1;
    const MAX_DESTINATION_BYTES: usize = 1024;

    const IPC_TIMEOUT: Duration = Duration::from_millis(500);
    const MAX_REPLY_BYTES: u64 = 4 * 1024 * 1024;
    const TITLE_REPLY_TIMEOUT: Duration = Duration::from_millis(300);

    #[derive(Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct Destination {
        version: u16,
        window: Option<Window>,
        pane: Option<Pane>,
    }

    #[derive(Debug, Deserialize, Serialize)]
    struct Window {
        instance: String,
        stable_id: String,
    }

    #[derive(Debug, Deserialize, Serialize)]
    struct Pane {
        socket: String,
        server: SocketIdentity,
        client: Client,
        pane_id: String,
        terminal_id: String,
    }

    #[derive(Debug, Deserialize, Serialize, Eq, PartialEq)]
    struct SocketIdentity {
        device: u64,
        inode: u64,
    }

    #[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
    struct Client {
        socket_inode: u64,
        pid: u32,
    }

    #[derive(Deserialize)]
    struct Workspace {
        name: String,
    }

    #[derive(Deserialize)]
    struct WindowInfo {
        #[serde(rename = "stableId")]
        stable_id: Option<String>,
        #[serde(default)]
        title: String,
        #[cfg(test)]
        #[serde(default)]
        address: Option<String>,
        #[serde(default)]
        pid: Option<u32>,
        mapped: bool,
        hidden: bool,
        workspace: Workspace,
    }

    impl WindowInfo {
        fn on_special_workspace(&self) -> bool {
            self.workspace.name.starts_with("special:")
        }

        fn eligible(&self) -> bool {
            self.mapped && !self.hidden && !self.on_special_workspace()
        }
    }

    #[derive(Deserialize)]
    struct PaneInfo {
        pane_id: String,
        terminal_id: String,
        workspace_id: String,
        tab_id: String,
    }

    #[derive(Deserialize)]
    struct Snapshot {
        focused_workspace_id: Option<String>,
        focused_tab_id: Option<String>,
        focused_pane_id: Option<String>,
    }

    trait Platform {
        fn hyprctl(&self, args: &[&str]) -> Result<String, FocusError>;
        fn herdr(&self, socket: &str, method: &str, params: Value) -> Result<Value, FocusError>;
        fn socket(&self, path: &str) -> Result<SocketIdentity, FocusError>;
        fn client(&self, socket: &str) -> Result<Client, FocusError>;
        fn client_window(
            &self,
            socket: &str,
            client: Client,
            instance: String,
        ) -> Result<Window, FocusError>;
    }

    struct Local;

    impl Platform for Local {
        fn hyprctl(&self, args: &[&str]) -> Result<String, FocusError> {
            run("hyprctl", args)
        }

        fn herdr(&self, socket: &str, method: &str, params: Value) -> Result<Value, FocusError> {
            let mut stream = UnixStream::connect(socket).map_err(|error| match error.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => FocusError::Stale,
                _ => FocusError::Platform,
            })?;
            stream
                .set_read_timeout(Some(IPC_TIMEOUT))
                .map_err(platform)?;
            stream
                .set_write_timeout(Some(IPC_TIMEOUT))
                .map_err(platform)?;

            let request = json!({"id": "tracr-focus", "method": method, "params": params});
            serde_json::to_writer(&mut stream, &request).map_err(platform)?;
            stream.write_all(b"\n").map_err(platform)?;

            let mut line = Vec::new();
            BufReader::new(stream)
                .take(MAX_REPLY_BYTES)
                .read_until(b'\n', &mut line)
                .map_err(platform)?;
            if !line.ends_with(b"\n") {
                return Err(FocusError::Platform);
            }
            let mut reply: Value = serde_json::from_slice(&line).map_err(platform)?;
            if reply["id"] != "tracr-focus" {
                return Err(FocusError::Platform);
            }
            if reply["error"]["code"] == "pane_not_found" {
                return Err(FocusError::Stale);
            }
            let result = reply["result"].take();
            if result.is_object() {
                Ok(result)
            } else {
                Err(FocusError::Platform)
            }
        }

        fn socket(&self, path: &str) -> Result<SocketIdentity, FocusError> {
            let metadata = fs::metadata(path).map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => FocusError::Stale,
                _ => FocusError::Platform,
            })?;
            if !metadata.file_type().is_socket() {
                return Err(FocusError::Stale);
            }
            Ok(SocketIdentity {
                device: metadata.dev(),
                inode: metadata.ino(),
            })
        }

        fn client(&self, socket: &str) -> Result<Client, FocusError> {
            // Herdr 0.9 uses an API socket for commands and a separate, persistent
            // Unix socket for the attached TUI. An exact pane focus affects every
            // attached client, so require one local peer with a single owner.
            let stem = Path::new(socket)
                .file_stem()
                .and_then(|name| name.to_str())
                .ok_or(FocusError::Unsupported)?;
            let transport = Path::new(socket).with_file_name(format!("{stem}-client.sock"));
            let transport = transport.to_str().ok_or(FocusError::Unsupported)?;
            let sockets = run("ss", &["-xnpH"])?;
            attached_client(&sockets, transport)
        }

        fn client_window(
            &self,
            socket: &str,
            client: Client,
            instance: String,
        ) -> Result<Window, FocusError> {
            // Herdr consumes OSC title updates sent to its nested pane tty.
            // Probe the current attachment's outer terminal instead.
            if client.pid == process::id() {
                return Err(FocusError::Unsupported);
            }
            let path = format!("/proc/{}/fd/1", client.pid);
            let mut terminal = OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NOCTTY)
                .open(path)
                .map_err(platform)?;
            if !terminal.is_terminal() || self.client(socket)? != client {
                return Err(FocusError::Stale);
            }
            let window = discover_window(self, instance, &mut terminal)?;
            if self.client(socket)? != client {
                return Err(FocusError::Stale);
            }
            Ok(window)
        }
    }

    fn attached_client(sockets: &str, transport: &str) -> Result<Client, FocusError> {
        let mut connected = sockets.lines().filter_map(|line| {
            let mut rest = line;
            for expected in ["u_str", "ESTAB", "", ""] {
                let field = rest.split_ascii_whitespace().next()?;
                if !expected.is_empty() && field != expected {
                    return None;
                }
                rest = rest.trim_start().strip_prefix(field)?;
            }
            let peer = rest
                .trim_start()
                .strip_prefix(transport)?
                .strip_prefix(' ')?;
            // Local inode, remote address (* for the unbound client), remote inode.
            peer.split_ascii_whitespace().nth(2)?.parse::<u64>().ok()
        });
        let socket_inode = connected.next().ok_or(FocusError::Stale)?;
        if connected.next().is_some() {
            return Err(FocusError::Ambiguous);
        }

        let pid = sockets
            .lines()
            .find_map(|line| {
                let mut fields = line.split_ascii_whitespace();
                if fields.next()? != "u_str" || fields.next()? != "ESTAB" {
                    return None;
                }
                if fields.nth(2)? != "*" || fields.next()?.parse::<u64>().ok()? != socket_inode {
                    return None;
                }
                let (_, owners) = line.split_once(" users:")?;
                let mut pids = owners.split("pid=").skip(1).map(|owner| {
                    owner
                        .split(',')
                        .next()
                        .and_then(|pid| pid.parse::<u32>().ok())
                });
                let pid = pids.next()??;
                (pid > 0 && pids.all(|owner| owner == Some(pid))).then_some(pid)
            })
            .ok_or(FocusError::Unsupported)?;

        Ok(Client { socket_inode, pid })
    }

    fn run(command: &str, args: &[&str]) -> Result<String, FocusError> {
        let output =
            Command::new(command)
                .args(args)
                .output()
                .map_err(|error| match error.kind() {
                    io::ErrorKind::NotFound => FocusError::Unsupported,
                    _ => FocusError::Platform,
                })?;
        // Recent hyprctl uses exit status 7 for a compositor dispatch error.
        // Keep its reply so the adapter can detect the legacy parser or a stale target.
        if !(output.status.success()
            || command == "hyprctl"
                && args.first() == Some(&"dispatch")
                && output.status.code() == Some(7))
        {
            return Err(FocusError::Platform);
        }
        String::from_utf8(output.stdout).map_err(platform)
    }

    fn platform(_: impl std::fmt::Debug) -> FocusError {
        FocusError::Platform
    }

    fn environment(name: &str) -> Option<String> {
        env::var(name).ok().filter(|value| !value.is_empty())
    }

    fn valid_id(id: &str) -> bool {
        !id.is_empty() && id.len() <= 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
    }

    fn valid_socket(socket: &str) -> bool {
        Path::new(socket).is_absolute()
            && socket.len() < 108
            && !socket.chars().any(char::is_control)
    }

    fn parse<T: DeserializeOwned>(value: Value) -> Result<T, FocusError> {
        serde_json::from_value(value).map_err(platform)
    }

    fn windows(platform: &impl Platform) -> Result<Vec<WindowInfo>, FocusError> {
        let reply = platform.hyprctl(&["-j", "clients"])?;
        serde_json::from_str(&reply).map_err(self::platform)
    }

    fn unique<T>(mut matches: impl Iterator<Item = T>) -> Result<Option<T>, FocusError> {
        let target = matches.next();
        if matches.next().is_some() {
            return Err(FocusError::Ambiguous);
        }
        Ok(target)
    }

    fn window_by_title(
        platform: &impl Platform,
        title: &str,
    ) -> Result<Option<WindowInfo>, FocusError> {
        unique(
            windows(platform)?
                .into_iter()
                .filter(|window| window.title == title),
        )
    }

    fn discover_window(
        platform: &impl Platform,
        instance: String,
        terminal: &mut impl Write,
    ) -> Result<Window, FocusError> {
        let mut nonce = [0u8; 16];
        fs::File::open("/dev/urandom")
            .and_then(|mut rng| rng.read_exact(&mut nonce))
            .map_err(self::platform)?;
        let mut title = String::from("tracr-focus-");
        for byte in nonce {
            use std::fmt::Write as _;
            write!(title, "{byte:02x}").expect("writing a String succeeds");
        }

        discover_window_with_title(platform, instance, terminal, &title, TITLE_REPLY_TIMEOUT)
    }

    fn discover_window_with_title(
        platform: &impl Platform,
        instance: String,
        terminal: &mut impl Write,
        title: &str,
        timeout: Duration,
    ) -> Result<Window, FocusError> {
        // Push and pop the outer terminal's title around an exact OSC marker.
        // No input query and no assumption about the active compositor window.
        let result = (|| {
            write!(terminal, "\x1b[22;2t\x1b]2;{title}\x1b\\").map_err(self::platform)?;
            terminal.flush().map_err(self::platform)?;
            let deadline = Instant::now() + timeout;
            loop {
                let retry_reason = match window_by_title(platform, title) {
                    Ok(Some(window)) if window.on_special_workspace() => {
                        return Err(FocusError::Unsupported);
                    }
                    Ok(Some(window)) if window.eligible() => {
                        let stable_id = window
                            .stable_id
                            .filter(|id| valid_id(id))
                            .ok_or(FocusError::Unsupported)?;
                        return Ok(Window {
                            instance,
                            stable_id,
                        });
                    }
                    // A mapped window can still be hidden during initialization.
                    // Keep the exact marker active until the window is eligible.
                    Ok(_) => FocusError::Stale,
                    Err(FocusError::Platform) => FocusError::Platform,
                    Err(error) => return Err(error),
                };
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(retry_reason);
                }
                thread::sleep(remaining.min(Duration::from_millis(15)));
            }
        })();
        terminal
            .write_all(b"\x1b[23;2t")
            .and_then(|_| terminal.flush())
            .map_err(self::platform)?;
        result
    }

    fn pane_info(
        platform: &impl Platform,
        socket: &str,
        method: &str,
        pane_id: &str,
    ) -> Result<PaneInfo, FocusError> {
        let mut result = platform.herdr(socket, method, json!({"pane_id": pane_id}))?;
        parse(result["pane"].take())
    }

    fn discover_current() -> Result<String, FocusError> {
        let tty = io::stdout();
        if !tty.is_terminal() || environment("TMUX").is_some() || environment("STY").is_some() {
            return Err(FocusError::Unsupported);
        }

        let instance = environment("HYPRLAND_INSTANCE_SIGNATURE");
        let (pane, window) = if environment("HERDR_ENV").as_deref() == Some("1") {
            if environment("HERDR_SESSION").is_some() {
                return Err(FocusError::Unsupported);
            }
            let socket = environment("HERDR_SOCKET_PATH")
                .filter(|path| valid_socket(path))
                .ok_or(FocusError::Unsupported)?;
            let id = environment("HERDR_PANE_ID").ok_or(FocusError::Unsupported)?;
            let server = Local.socket(&socket)?;
            let client = Local.client(&socket)?;
            let info = pane_info(&Local, &socket, "pane.get", &id)?;
            let window = instance
                .map(|instance| Local.client_window(&socket, client, instance))
                .transpose()?;
            let pane = Pane {
                socket,
                server,
                client,
                pane_id: info.pane_id,
                terminal_id: info.terminal_id,
            };
            verify_herdr_client(&Local, &pane)?;
            (Some(pane), window)
        } else {
            let instance = instance.ok_or(FocusError::Unsupported)?;
            (
                None,
                Some(discover_window(&Local, instance, &mut tty.lock())?),
            )
        };
        encode(Destination {
            version: REGISTRATION_VERSION,
            window,
            pane,
        })
    }

    fn encode(destination: Destination) -> Result<String, FocusError> {
        let encoded = serde_json::to_string(&destination).map_err(platform)?;
        if encoded.len() > MAX_DESTINATION_BYTES {
            return Err(FocusError::Unsupported);
        }
        Ok(encoded)
    }

    fn decode(encoded: &str) -> Result<Destination, FocusError> {
        if encoded.len() > MAX_DESTINATION_BYTES {
            return Err(FocusError::Unsupported);
        }
        let destination: Destination =
            serde_json::from_str(encoded).map_err(|_| FocusError::Unsupported)?;
        if destination.version != REGISTRATION_VERSION
            || (destination.pane.is_none() && destination.window.is_none())
            || destination
                .window
                .as_ref()
                .is_some_and(|window| !valid_id(&window.stable_id))
            || destination
                .pane
                .as_ref()
                .is_some_and(|pane| !valid_socket(&pane.socket))
        {
            return Err(FocusError::Unsupported);
        }
        Ok(destination)
    }

    pub(super) fn matches_window(payload: &str, instance: &str, id: &str) -> bool {
        decode(payload)
            .ok()
            .and_then(|d| d.window)
            .is_some_and(|w| w.instance == instance && w.stable_id == id)
    }

    fn verify_window(platform: &impl Platform, window: &Window) -> Result<(), FocusError> {
        let found = unique(
            windows(platform)?
                .into_iter()
                .filter(|info| info.stable_id.as_deref() == Some(window.stable_id.as_str())),
        )?
        .ok_or(FocusError::Stale)?;
        if !found.eligible() {
            return Err(FocusError::Stale);
        }
        Ok(())
    }

    // Fixture-only metadata checks: these do not prove terminal ownership.
    #[cfg(test)]
    fn verified_window_with(
        platform: &impl Platform,
        payload: &str,
        instance: &str,
    ) -> Result<super::VerifiedWindow, FocusError> {
        if payload.len() > MAX_DESTINATION_BYTES {
            return Err(FocusError::Unsupported);
        }
        let destination: Destination =
            serde_json::from_str(payload).map_err(|_| FocusError::Unsupported)?;
        if destination.version != 2 {
            return Err(FocusError::Unsupported);
        }
        let window = destination.window.as_ref().ok_or(FocusError::Unsupported)?;
        if !valid_id(&window.stable_id) {
            return Err(FocusError::Unsupported);
        }
        if window.instance != instance {
            return Err(FocusError::Stale);
        }
        if let Some(pane) = &destination.pane {
            if !valid_socket(&pane.socket) {
                return Err(FocusError::Unsupported);
            }
            verify_herdr_pane(platform, pane)?;
        }
        let info = unique(
            windows(platform)?
                .into_iter()
                .filter(|info| info.stable_id.as_deref() == Some(&window.stable_id)),
        )?
        .ok_or(FocusError::Stale)?;
        if !info.eligible() {
            return Err(FocusError::Stale);
        }
        let address = info
            .address
            .filter(|s| s.strip_prefix("0x").is_some_and(valid_id))
            .ok_or(FocusError::Platform)?;
        let pid = info
            .pid
            .filter(|pid| *pid > 0)
            .ok_or(FocusError::Platform)?;
        Ok(super::VerifiedWindow {
            instance: instance.into(),
            stable_id: window.stable_id.clone(),
            address,
            pid,
            pane: destination.pane.map(|pane| super::VerifiedPane {
                pane_id: pane.pane_id,
                terminal_id: pane.terminal_id,
            }),
        })
    }

    fn preview_id(platform: &impl Platform, group: i32) -> Result<String, FocusError> {
        // The preview process is the group leader. Exclude detached clients and
        // require exactly one eligible window in the still-live group.
        if group <= 1 || unsafe { libc::getpgid(group) } != group {
            return Err(FocusError::Stale);
        }
        matching_preview(windows(platform)?, group)
    }

    fn matching_preview(clients: Vec<WindowInfo>, group: i32) -> Result<String, FocusError> {
        unique(clients.into_iter().filter(|info| {
            info.eligible()
                && info
                    .pid
                    .and_then(|p| i32::try_from(p).ok())
                    .is_some_and(|pid| pid > 1 && unsafe { libc::getpgid(pid) } == group)
        }))?
        .and_then(|w| w.stable_id)
        .filter(|id| valid_id(id))
        .ok_or(FocusError::Stale)
    }

    pub(super) fn focus_preview(pid: u32) -> Result<(), FocusError> {
        let instance = environment("HYPRLAND_INSTANCE_SIGNATURE").ok_or(FocusError::Unsupported)?;
        let group = i32::try_from(pid).map_err(|_| FocusError::Stale)?;
        let window = Window {
            instance,
            stable_id: preview_id(&Local, group)?,
        };
        focus_window(&Local, &window, &mut || {
            if preview_id(&Local, group)? != window.stable_id {
                return Err(FocusError::Stale);
            }
            Ok(())
        })
    }

    fn focus_window(
        platform: &impl Platform,
        window: &Window,
        revalidate: &mut dyn FnMut() -> Result<(), FocusError>,
    ) -> Result<(), FocusError> {
        let selector = format!("stableid:{}", window.stable_id);
        let lua = format!("hl.dsp.focus({{ window = \"{selector}\" }})");
        revalidate()?;
        let mut reply = platform.hyprctl(&["dispatch", &lua])?;
        if reply.trim() == "Invalid dispatcher" {
            revalidate()?;
            reply = platform.hyprctl(&["dispatch", "focuswindow", &selector])?;
        }
        if reply.trim() == "ok" {
            let active = platform.hyprctl(&["-j", "activewindow"])?;
            let active: Value = serde_json::from_str(&active).map_err(self::platform)?;
            if active["stableId"] == window.stable_id {
                return Ok(());
            }
        }
        verify_window(platform, window)?;
        Err(FocusError::Platform)
    }

    fn verify_herdr_client(platform: &impl Platform, pane: &Pane) -> Result<(), FocusError> {
        if platform.socket(&pane.socket)? != pane.server
            || platform.client(&pane.socket)? != pane.client
        {
            return Err(FocusError::Stale);
        }
        Ok(())
    }

    fn verify_herdr_pane(platform: &impl Platform, pane: &Pane) -> Result<(), FocusError> {
        verify_herdr_client(platform, pane)?;
        let info = pane_info(platform, &pane.socket, "pane.get", &pane.pane_id)?;
        if info.pane_id != pane.pane_id || info.terminal_id != pane.terminal_id {
            return Err(FocusError::Stale);
        }
        Ok(())
    }

    fn focus_pane(
        platform: &impl Platform,
        pane: &Pane,
        revalidate: &mut dyn FnMut() -> Result<(), FocusError>,
    ) -> Result<(), FocusError> {
        verify_herdr_pane(platform, pane)?;
        revalidate()?;
        let selected = pane_info(platform, &pane.socket, "pane.focus", &pane.pane_id)?;
        if selected.pane_id != pane.pane_id || selected.terminal_id != pane.terminal_id {
            return Err(FocusError::Stale);
        }
        let mut result = platform.herdr(&pane.socket, "session.snapshot", json!({}))?;
        let snapshot: Snapshot = parse(result["snapshot"].take())?;
        verify_herdr_client(platform, pane)?;
        if snapshot.focused_pane_id.as_deref() == Some(&selected.pane_id)
            && snapshot.focused_tab_id.as_deref() == Some(&selected.tab_id)
            && snapshot.focused_workspace_id.as_deref() == Some(&selected.workspace_id)
        {
            return Ok(());
        }
        Err(FocusError::Platform)
    }

    fn activate(
        platform: &impl Platform,
        mut destination: Destination,
        instance: Option<&str>,
        caller_socket: Option<&str>,
        revalidate: &mut dyn FnMut() -> Result<(), FocusError>,
    ) -> Result<(), FocusError> {
        // A pane survives client detach/reattach. Resolve its new outer window
        // from the single live attachment, even if the old window still exists.
        if let Some(pane) = &mut destination.pane {
            if platform.socket(&pane.socket)? != pane.server {
                return Err(FocusError::Stale);
            }
            let client = platform.client(&pane.socket)?;
            if client != pane.client {
                if let Some(window) = &mut destination.window {
                    let instance = instance.ok_or(FocusError::Unsupported)?;
                    *window = platform.client_window(&pane.socket, client, instance.to_owned())?;
                }
                pane.client = client;
            }
        }
        if let Some(window) = &destination.window {
            if instance != Some(window.instance.as_str()) {
                return Err(FocusError::Stale);
            }
            verify_window(platform, window)?;
        } else if destination
            .pane
            .as_ref()
            .is_some_and(|pane| caller_socket != Some(&pane.socket))
        {
            // Without a compositor destination, only the same Herdr client
            // can make the target pane visible to the caller.
            return Err(FocusError::Unsupported);
        }
        if let Some(pane) = &destination.pane {
            focus_pane(platform, pane, revalidate)?;
        }
        if let Some(window) = &destination.window {
            focus_window(platform, window, revalidate)?;
        }
        Ok(())
    }

    pub(super) struct Adapter;

    impl FocusAdapter for Adapter {
        fn registration_version(&self) -> u16 {
            REGISTRATION_VERSION
        }

        fn discover(&self) -> Result<String, FocusError> {
            discover_current()
        }

        #[cfg(test)]
        fn supports_payload(&self, payload: &str) -> bool {
            decode(payload).is_ok()
        }

        fn focus(
            &self,
            payload: &str,
            revalidate: &mut dyn FnMut() -> Result<(), FocusError>,
        ) -> Result<(), FocusError> {
            let instance = environment("HYPRLAND_INSTANCE_SIGNATURE");
            let caller_socket = (environment("HERDR_ENV").as_deref() == Some("1"))
                .then(|| environment("HERDR_SOCKET_PATH"))
                .flatten();
            activate(
                &Local,
                decode(payload)?,
                instance.as_deref(),
                caller_socket.as_deref(),
                revalidate,
            )
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::RefCell;
        use std::collections::VecDeque;

        #[derive(Default)]
        struct Fixture {
            commands: RefCell<VecDeque<(Vec<&'static str>, &'static str)>>,
            requests: RefCell<VecDeque<(&'static str, Value, Value)>>,
        }

        impl Fixture {
            fn assert_finished(&self) {
                assert!(self.commands.borrow().is_empty());
                assert!(self.requests.borrow().is_empty());
            }
        }

        #[test]
        fn preview_focus_requires_one_eligible_group_window() {
            let pid = process::id();
            let group = unsafe { libc::getpgrp() };
            let client = |id: &str, pid, hidden| {
                serde_json::from_value::<WindowInfo>(
                json!({"stableId":id,"pid":pid,"mapped":true,"hidden":hidden,"workspace":{"name":"1"}})
            ).unwrap()
            };
            assert_eq!(
                matching_preview(
                    vec![
                        client("f1", pid, false),
                        client("f2", 0, false),
                        client("f3", pid, true)
                    ],
                    group
                )
                .unwrap(),
                "f1"
            );
            assert!(matches!(
                matching_preview(
                    vec![client("f1", pid, false), client("f3", pid, false)],
                    group
                ),
                Err(FocusError::Ambiguous)
            ));
            assert!(matching_preview(vec![client("invalid!", pid, false)], group).is_err());
        }

        impl Platform for Fixture {
            fn hyprctl(&self, args: &[&str]) -> Result<String, FocusError> {
                let (expected, response) = self.commands.borrow_mut().pop_front().unwrap();
                assert_eq!(args, expected);
                Ok(response.into())
            }

            fn herdr(
                &self,
                socket: &str,
                method: &str,
                params: Value,
            ) -> Result<Value, FocusError> {
                assert_eq!(socket, "/tmp/herdr.sock");
                let (expected, expected_params, response) =
                    self.requests.borrow_mut().pop_front().unwrap();
                assert_eq!(method, expected);
                assert_eq!(params, expected_params);
                Ok(response)
            }

            fn client_window(
                &self,
                socket: &str,
                client: Client,
                instance: String,
            ) -> Result<Window, FocusError> {
                assert_eq!(socket, "/tmp/herdr.sock");
                assert_eq!(client, self.client(socket)?);
                assert_eq!(instance, "hypr-instance");
                Ok(window())
            }

            fn socket(&self, _: &str) -> Result<SocketIdentity, FocusError> {
                Ok(SocketIdentity {
                    device: 8,
                    inode: 9,
                })
            }

            fn client(&self, _: &str) -> Result<Client, FocusError> {
                Ok(Client {
                    socket_inode: 10,
                    pid: 11,
                })
            }
        }

        const CLIENTS: &str = r#"[{"stableId":"18000001","title":"terminal","mapped":true,"hidden":false,"workspace":{"name":"2"}},{"stableId":"180000ab","title":"terminal","mapped":true,"hidden":false,"workspace":{"name":"8"}}]"#;
        const MATCH: &str = r#"{"stableId":"180000ab"}"#;
        const DISPATCH: &str = r#"hl.dsp.focus({ window = "stableid:180000ab" })"#;

        fn window() -> Window {
            Window {
                instance: "hypr-instance".into(),
                stable_id: "180000ab".into(),
            }
        }

        fn destination() -> Destination {
            Destination {
                version: REGISTRATION_VERSION,
                window: Some(window()),
                pane: None,
            }
        }

        fn herdr_destination() -> Destination {
            Destination {
                pane: Some(Pane {
                    socket: "/tmp/herdr.sock".into(),
                    server: SocketIdentity {
                        device: 8,
                        inode: 9,
                    },
                    client: Client {
                        socket_inode: 10,
                        pid: 11,
                    },
                    pane_id: "w8:p2".into(),
                    terminal_id: "t42".into(),
                }),
                ..destination()
            }
        }

        #[test]
        fn lookup_rejects_payload_versions_and_checks_fixture_fields() {
            let legacy = super::super::PlatformRegistration::test_raw(1, "{}");
            assert_eq!(
                super::super::verified_window(&legacy),
                Err(FocusError::Unsupported)
            );
            let payload = r#"{"version":2,"window":{"instance":"hypr-instance","stable_id":"180000ab"},"pane":null}"#;
            let unproven = super::super::PlatformRegistration::test_raw(2, payload);
            assert_eq!(
                super::super::verified_window(&unproven),
                Err(FocusError::Unsupported)
            );
            let platform = Fixture::default();
            platform.commands.borrow_mut().push_back((vec!["-j", "clients"], r#"[{"stableId":"180000ab","address":"0x123abc","pid":123,"mapped":true,"hidden":false,"workspace":{"name":"2"}}]"#));
            let found = verified_window_with(&platform, payload, "hypr-instance").unwrap();
            assert_eq!(found.address, "0x123abc");
            assert_eq!(found.stable_id, "180000ab");
            assert_eq!(found.pid, 123);
            assert_eq!(
                verified_window_with(&platform, payload, "different"),
                Err(FocusError::Stale)
            );
            platform
                .commands
                .borrow_mut()
                .push_back((vec!["-j", "clients"], "[]"));
            assert_eq!(
                verified_window_with(&platform, payload, "hypr-instance"),
                Err(FocusError::Stale)
            );
            platform.assert_finished();
        }

        #[test]
        fn lookup_validates_herdr_pane_identity() {
            let payload = r#"{"version":2,"window":{"instance":"hypr-instance","stable_id":"180000ab"},"pane":{"socket":"/tmp/herdr.sock","server":{"device":8,"inode":9},"client":{"socket_inode":10,"pid":11},"pane_id":"w8:p2","terminal_id":"t42"}}"#;
            let platform = Fixture::default();
            platform.requests.borrow_mut().push_back(("pane.get", json!({"pane_id":"w8:p2"}), json!({"pane":{"pane_id":"w8:p2","terminal_id":"t42","workspace_id":"w8","tab_id":"tab"}})));
            platform.commands.borrow_mut().push_back((vec!["-j", "clients"], r#"[{"stableId":"180000ab","address":"0x123abc","pid":123,"mapped":true,"hidden":false,"workspace":{"name":"2"}}]"#));
            let window = verified_window_with(&platform, payload, "hypr-instance").unwrap();
            let pane = window.pane.unwrap();
            assert_eq!(pane.pane_id, "w8:p2");
            assert_eq!(pane.terminal_id, "t42");
            platform.assert_finished();
        }

        #[test]
        fn discovery_requires_exact_unique_marker_and_restores_title() {
            const RESPONSE: &str = r#"[{"stableId":"18000001","title":"marker-extra","pid":12,"mapped":true,"hidden":false,"workspace":{"name":"2"}},{"stableId":"180000ab","title":"marker","pid":12,"mapped":true,"hidden":false,"workspace":{"name":"8"}}]"#;
            const UNMAPPED: &str = r#"[{"stableId":"180000ab","title":"marker","mapped":false,"hidden":true,"workspace":{"name":""}}]"#;
            const HIDDEN: &str = r#"[{"stableId":"180000ab","title":"marker","mapped":true,"hidden":true,"workspace":{"name":"8"}}]"#;
            let platform = Fixture::default();
            platform.commands.borrow_mut().extend([
                (vec!["-j", "clients"], "[]"),
                (vec!["-j", "clients"], "incomplete IPC response"),
                (vec!["-j", "clients"], UNMAPPED),
                (vec!["-j", "clients"], HIDDEN),
                (vec!["-j", "clients"], RESPONSE),
            ]);
            let mut tty = Vec::new();
            let destination = discover_window_with_title(
                &platform,
                "hypr-instance".into(),
                &mut tty,
                "marker",
                TITLE_REPLY_TIMEOUT,
            )
            .unwrap();
            assert_eq!(destination.stable_id, "180000ab");
            assert_eq!(tty, b"\x1b[22;2t\x1b]2;marker\x1b\\\x1b[23;2t");
            platform.assert_finished();

            platform
                .commands
                .borrow_mut()
                .push_back((vec!["-j", "clients"], CLIENTS));
            let mut tty = Vec::new();
            let result = discover_window_with_title(
                &platform,
                "hypr-instance".into(),
                &mut tty,
                "terminal",
                TITLE_REPLY_TIMEOUT,
            );
            assert_eq!(result.unwrap_err(), FocusError::Ambiguous);
            assert!(tty.ends_with(b"\x1b[23;2t"));
            platform.assert_finished();
        }

        #[test]
        fn discovery_never_uses_a_special_workspace_or_missing_stable_id() {
            let platform = Fixture::default();
            for response in [
                r#"[{"stableId":"180000ab","title":"marker","mapped":true,"hidden":true,"workspace":{"name":"special:scratch"}}]"#,
                r#"[{"title":"marker","mapped":true,"hidden":false,"workspace":{"name":"8"}}]"#,
            ] {
                platform
                    .commands
                    .borrow_mut()
                    .push_back((vec!["-j", "clients"], response));
                let mut tty = Vec::new();
                assert_eq!(
                    discover_window_with_title(
                        &platform,
                        "hypr-instance".into(),
                        &mut tty,
                        "marker",
                        TITLE_REPLY_TIMEOUT,
                    )
                    .unwrap_err(),
                    FocusError::Unsupported
                );
                assert!(tty.ends_with(b"\x1b[23;2t"));
                platform.assert_finished();
            }
        }

        #[test]
        fn discovery_restores_title_when_the_marker_times_out() {
            let platform = Fixture::default();
            platform
                .commands
                .borrow_mut()
                .push_back((vec!["-j", "clients"], "[]"));
            let mut tty = Vec::new();
            let result = discover_window_with_title(
                &platform,
                "hypr-instance".into(),
                &mut tty,
                "marker",
                Duration::ZERO,
            );
            assert_eq!(result.unwrap_err(), FocusError::Stale);
            assert_eq!(tty, b"\x1b[22;2t\x1b]2;marker\x1b\\\x1b[23;2t");
            platform.assert_finished();
        }

        #[test]
        fn window_focus_uses_lua_or_legacy_with_exact_readback() {
            for legacy in [false, true] {
                let platform = Fixture::default();
                platform.commands.borrow_mut().extend([
                    (vec!["-j", "clients"], CLIENTS),
                    (
                        vec!["dispatch", DISPATCH],
                        if legacy { "Invalid dispatcher" } else { "ok" },
                    ),
                ]);
                if legacy {
                    platform
                        .commands
                        .borrow_mut()
                        .push_back((vec!["dispatch", "focuswindow", "stableid:180000ab"], "ok"));
                }
                platform
                    .commands
                    .borrow_mut()
                    .push_back((vec!["-j", "activewindow"], MATCH));
                assert_eq!(
                    activate(
                        &platform,
                        destination(),
                        Some("hypr-instance"),
                        None,
                        &mut || Ok(())
                    ),
                    Ok(())
                );
                platform.assert_finished();
            }
        }

        #[test]
        fn window_focus_rejects_stale_and_failed_destinations() {
            let platform = Fixture::default();
            assert_eq!(
                activate(
                    &platform,
                    destination(),
                    Some("different"),
                    None,
                    &mut || Ok(())
                ),
                Err(FocusError::Stale)
            );
            platform
                .commands
                .borrow_mut()
                .push_back((vec!["-j", "clients"], "[]"));
            assert_eq!(
                activate(
                    &platform,
                    destination(),
                    Some("hypr-instance"),
                    None,
                    &mut || Ok(())
                ),
                Err(FocusError::Stale)
            );
            platform.commands.borrow_mut().extend([
                (vec!["-j", "clients"], CLIENTS),
                (vec!["dispatch", DISPATCH], "ok"),
                (vec!["-j", "activewindow"], r#"{"stableId":"18000001"}"#),
                (vec!["-j", "clients"], CLIENTS),
            ]);
            assert_eq!(
                activate(
                    &platform,
                    destination(),
                    Some("hypr-instance"),
                    None,
                    &mut || Ok(())
                ),
                Err(FocusError::Platform)
            );
            platform.assert_finished();
        }

        #[test]
        fn revalidation_failure_prevents_window_dispatch_and_legacy_retry() {
            let platform = Fixture::default();
            platform
                .commands
                .borrow_mut()
                .push_back((vec!["-j", "clients"], CLIENTS));
            assert_eq!(
                activate(
                    &platform,
                    destination(),
                    Some("hypr-instance"),
                    None,
                    &mut || Err(FocusError::Stale)
                ),
                Err(FocusError::Stale),
            );
            platform.assert_finished();

            platform.commands.borrow_mut().extend([
                (vec!["-j", "clients"], CLIENTS),
                (vec!["dispatch", DISPATCH], "Invalid dispatcher"),
            ]);
            let mut decisions = [Ok(()), Err(FocusError::Stale)].into_iter();
            assert_eq!(
                activate(
                    &platform,
                    destination(),
                    Some("hypr-instance"),
                    None,
                    &mut || decisions.next().unwrap()
                ),
                Err(FocusError::Stale),
            );
            platform.assert_finished();
        }

        #[test]
        fn herdr_requires_one_attached_client_with_one_local_owner() {
            let listener = r#"u_str LISTEN 0 128 /tmp/my herdr-client.sock 99 * 0 users:(("herdr",pid=120,fd=8))"#;
            let attached = r#"u_str ESTAB 0 0 /tmp/my herdr-client.sock 12 * 22 users:(("herdr",pid=120,fd=9))"#;
            let peer = r#"u_str ESTAB 0 0 * 22 /tmp/my herdr-client.sock 12 users:(("herdr",pid=38,fd=5),("herdr",pid=38,fd=6))"#;
            let socket = "/tmp/my herdr-client.sock";
            assert_eq!(attached_client(listener, socket), Err(FocusError::Stale));
            assert_eq!(
                attached_client(attached, socket),
                Err(FocusError::Unsupported)
            );
            assert_eq!(
                attached_client(&format!("{listener}\n{attached}\n{peer}"), socket),
                Ok(Client {
                    socket_inode: 22,
                    pid: 38
                }),
            );
            let other = r#"u_str ESTAB 0 0 /tmp/my herdr-client.sock 13 * 23 users:(("herdr",pid=120,fd=11))"#;
            assert_eq!(
                attached_client(&format!("{listener}\n{attached}\n{peer}\n{other}"), socket),
                Err(FocusError::Ambiguous),
            );
        }

        #[test]
        fn herdr_focus_checks_terminal_and_viewport_before_focusing_window() {
            let platform = Fixture::default();
            let params = json!({"pane_id":"w8:p2"});
            let pane = json!({"pane":{"pane_id":"w8:p2","terminal_id":"t42","workspace_id":"w8","tab_id":"w8:t3"}});
            for (focused_workspace, expected) in [("w8", Ok(())), ("w3", Err(FocusError::Platform))]
            {
                platform
                    .commands
                    .borrow_mut()
                    .push_back((vec!["-j", "clients"], CLIENTS));
                platform.requests.borrow_mut().extend([
                    ("pane.get", params.clone(), pane.clone()),
                    ("pane.focus", params.clone(), pane.clone()),
                    ("session.snapshot", json!({}), json!({"snapshot":{
                        "focused_pane_id":"w8:p2","focused_workspace_id":focused_workspace,"focused_tab_id":"w8:t3"
                    }})),
                ]);
                if expected.is_ok() {
                    platform.commands.borrow_mut().extend([
                        (vec!["dispatch", DISPATCH], "ok"),
                        (vec!["-j", "activewindow"], MATCH),
                    ]);
                }
                assert_eq!(
                    activate(
                        &platform,
                        herdr_destination(),
                        Some("hypr-instance"),
                        None,
                        &mut || Ok(())
                    ),
                    expected
                );
                platform.assert_finished();
            }
            platform.requests.borrow_mut().push_back(("pane.get", params, json!({
                "pane":{"pane_id":"w8:p2","terminal_id":"t99","workspace_id":"w8","tab_id":"w8:t3"}
            })));
            let destination = Destination {
                window: None,
                ..herdr_destination()
            };
            assert_eq!(
                activate(
                    &platform,
                    destination,
                    None,
                    Some("/tmp/herdr.sock"),
                    &mut || Ok(())
                ),
                Err(FocusError::Stale)
            );
            platform.assert_finished();
        }

        #[test]
        fn reattached_herdr_client_resolves_its_current_window_from_either_origin() {
            for caller in [None, Some("/tmp/herdr.sock")] {
                let platform = Fixture::default();
                let mut target = herdr_destination();
                target.pane.as_mut().unwrap().client.socket_inode = 99;
                target.window.as_mut().unwrap().stable_id = "18000001".into();
                platform.commands.borrow_mut().extend([
                    (vec!["-j", "clients"], CLIENTS),
                    (vec!["dispatch", DISPATCH], "ok"),
                    (vec!["-j", "activewindow"], MATCH),
                ]);
                let params = json!({"pane_id":"w8:p2"});
                let pane = json!({"pane":{"pane_id":"w8:p2","terminal_id":"t42","workspace_id":"w8","tab_id":"w8:t3"}});
                platform.requests.borrow_mut().extend([
                    ("pane.get", params.clone(), pane.clone()),
                    ("pane.focus", params, pane),
                    ("session.snapshot", json!({}), json!({"snapshot":{
                        "focused_pane_id":"w8:p2","focused_workspace_id":"w8","focused_tab_id":"w8:t3"
                    }})),
                ]);
                assert_eq!(
                    activate(
                        &platform,
                        target,
                        Some("hypr-instance"),
                        caller,
                        &mut || Ok(())
                    ),
                    Ok(())
                );
                platform.assert_finished();
            }
        }

        #[test]
        fn linux_registration_keeps_the_existing_wire_format() {
            use super::super::{
                PlatformRegistration, recognizes_registration, supports_registration,
            };

            const PAYLOAD: &str = r#"{"version":1,"window":{"instance":"hypr-instance","stable_id":"180000ab"},"pane":{"socket":"/tmp/herdr.sock","server":{"device":8,"inode":9},"client":{"socket_inode":10,"pid":11},"pane_id":"w8:p2","terminal_id":"t42"}}"#;
            let registration =
                PlatformRegistration::test_raw(1, encode(herdr_destination()).unwrap());
            assert_eq!(registration.payload, PAYLOAD);
            let serialized = serde_json::to_string(&registration).unwrap();
            assert_eq!(
                serialized,
                format!(
                    r#"{{"version":1,"payload":{}}}"#,
                    serde_json::to_string(PAYLOAD).unwrap()
                )
            );
            let received = serde_json::from_str::<PlatformRegistration>(&serialized).unwrap();
            assert!(received.fits_host_wire());
            assert!(recognizes_registration(&received));
            assert!(supports_registration(&received));
            assert!(recognizes_registration(&PlatformRegistration::test_raw(
                1, "{}"
            )));
            assert!(!supports_registration(&PlatformRegistration::test_raw(
                1, "{}"
            )));
            assert!(!recognizes_registration(&PlatformRegistration::test_raw(
                2, PAYLOAD
            )));
        }

        #[test]
        fn registration_is_versioned_bounded_and_only_accepts_exact_selectors() {
            let registration = encode(herdr_destination()).unwrap();
            assert!(registration.len() < MAX_DESTINATION_BYTES);
            let mut decoded = decode(&registration).unwrap();
            assert_eq!(decoded.window.as_ref().unwrap().stable_id, "180000ab");
            decoded.version += 1;
            assert_eq!(
                decode(&encode(decoded).unwrap()).unwrap_err(),
                FocusError::Unsupported
            );
            assert_eq!(
                decode(&" ".repeat(MAX_DESTINATION_BYTES + 1)).unwrap_err(),
                FocusError::Unsupported
            );
            let mut malformed = destination();
            malformed.window.as_mut().unwrap().stable_id = "0x99;".into();
            assert_eq!(
                decode(&encode(malformed).unwrap()).unwrap_err(),
                FocusError::Unsupported
            );
        }
    }
}
