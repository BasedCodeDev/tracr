//! Read activity from live local Codex writers outside the shared app server.
#[cfg(unix)]
use crate::domain::ProviderId;
use crate::platform::TracrOpenOptions;
use crate::{
    config::SourceConfig,
    domain::{RuntimeStatus, SessionKey},
};
use serde_json::Value;
#[cfg(unix)]
use std::os::{
    fd::AsRawFd,
    fd::{FromRawFd, OwnedFd},
    unix::fs::MetadataExt,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[cfg(unix)]
use std::{ffi::CString, fs};

#[cfg(any(unix, test))]
use std::collections::HashSet;

const READ_LIMIT: u64 = 1024 * 1024;
#[cfg(any(unix, test))]
const MAX_REQUEST_ID: usize = 256;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Observation {
    pub status: RuntimeStatus,
    pub request_id: Option<String>,
}

#[cfg(any(unix, test))]
impl Observation {
    fn status(status: RuntimeStatus) -> Self {
        Self {
            status,
            request_id: None,
        }
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub(crate) struct Writer {
    pub(crate) pid: u32,
    major: u32,
    minor: u32,
    inode: u64,
}

#[cfg(unix)]
impl Writer {
    fn parse(line: &str) -> Option<Self> {
        let mut fields = line.split_whitespace();
        fields.next()?;
        if fields.next()? != "FLOCK" || fields.next()? != "ADVISORY" || fields.next()? != "WRITE" {
            return None;
        }
        let pid = fields.next()?.parse().ok()?;
        let mut file = fields.next()?.split(':');
        Some(Self {
            pid,
            major: u32::from_str_radix(file.next()?, 16).ok()?,
            minor: u32::from_str_radix(file.next()?, 16).ok()?,
            inode: file.next()?.parse().ok()?,
        })
    }
}

#[cfg(unix)]
fn writers() -> std::io::Result<HashSet<Writer>> {
    Ok(fs::read_to_string("/proc/locks")?
        .lines()
        .filter_map(Writer::parse)
        .collect())
}

/// Kernel identity of a live process. The start tick distinguishes PID reuse.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Process {
    pub pid: u32,
    pub parent: u32,
    pub group: u32,
    started: u64,
}

#[cfg(unix)]
pub(crate) fn process(pid: u32) -> std::io::Result<Process> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let fields: Vec<_> = stat
        .rsplit_once(") ")
        .map(|(_, fields)| fields.split_whitespace().collect())
        .unwrap_or_default();
    let invalid = || std::io::Error::other("Could not verify terminal process identity.");
    Ok(Process {
        pid,
        parent: fields
            .get(1)
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid)?,
        group: fields
            .get(2)
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid)?,
        started: fields
            .get(19)
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid)?,
    })
}

#[cfg(unix)]
fn descriptor_writer(fd: &fs::DirEntry, pid: u32) -> std::io::Result<Option<Writer>> {
    let info =
        fs::read_to_string(PathBuf::from(format!("/proc/{pid}/fdinfo")).join(fd.file_name()))?;
    Ok(info
        .lines()
        .filter_map(|line| Writer::parse(line.strip_prefix("lock:")?))
        .find(|held| held.pid == pid))
}

// A global lock listing can omit an entry during concurrent process exit.
// Once the client is known, enumerate its own descriptors independently.
#[cfg(unix)]
fn client_writers(pid: u32) -> std::io::Result<HashSet<Writer>> {
    let mut locks = HashSet::new();
    for fd in fs::read_dir(format!("/proc/{pid}/fd"))? {
        let fd = fd?;
        let path = match fs::read_link(fd.path()) {
            Ok(path) => path,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "thread-writer-locks")
            && let Some(lock) = descriptor_writer(&fd, pid)?
        {
            locks.insert(lock);
        }
    }
    Ok(locks)
}

/// Resolve the exact lock inode, even when the writer has no rollout open.
pub(crate) fn exact_writer(home: &Path, id: &str) -> Result<Option<Process>, String> {
    if !matches!(
        Path::new(id).components().collect::<Vec<_>>().as_slice(),
        [std::path::Component::Normal(_)]
    ) {
        return Err("Invalid conversation writer identity.".into());
    }
    let path = home.join("thread-writer-locks").join(format!("{id}.lock"));
    let file = match OpenOptions::new().read(true).no_follow().open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Unexpected conversation writer lock file.".into());
    }
    #[cfg(windows)]
    {
        fs2::FileExt::try_lock_shared(&file).map_err(|error| {
            format!("Cannot verify the owner of the conversation writer: {error}")
        })?;
        Ok(None)
    }
    #[cfg(unix)]
    {
        // The shared probe is nonblocking and never creates or truncates the native lock.
        // SAFETY: the file descriptor remains open until this function returns.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
            return Ok(None);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::WouldBlock {
            return Err(error.to_string());
        }
        // System-wide lock enumeration is only a source of candidates.
        // The kernel can change that list while a command is exiting. Verify
        // the actual descriptor and lock, including for the daemon peer when
        // its record is missing from the global scan.
        let candidates = writers().map_err(|e| e.to_string())?;
        let mut seen = HashSet::new();
        for pid in candidates
            .iter()
            .filter(|w| w.inode == metadata.ino())
            .map(|w| w.pid)
            .chain(std::iter::once_with(|| super::codex::daemon_pid(home)).flatten())
        {
            if !seen.insert(pid) {
                continue;
            }
            let Ok(owner) = process(pid) else { continue };
            let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                // Btrfs stat and /proc/locks report different device IDs.
                // Compare both stat results, then check the lock on this fd.
                let same_file = || {
                    fs::metadata(fd.path())
                        .is_ok_and(|m| (m.dev(), m.ino()) == (metadata.dev(), metadata.ino()))
                };
                if same_file()
                    && descriptor_writer(&fd, pid)
                        .ok()
                        .flatten()
                        .is_some_and(|held| held.inode == metadata.ino())
                    && process(pid).ok().as_ref() == Some(&owner)
                    && same_file()
                {
                    return Ok(Some(owner));
                }
            }
        }
        Err("Could not identify the process holding the conversation writer.".into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct GroupWriters {
    pub leader: Process,
    pub conversations: BTreeMap<String, (Writer, Process, bool)>,
}

#[cfg(unix)]
fn guardian_rollout(paths: &[PathBuf], id: &str) -> bool {
    paths.iter().any(|p| {
        let Some(mut reader) = fs::File::open(p)
            .ok()
            .map(|f| BufReader::new(f.take(READ_LIMIT)))
        else {
            return false;
        };
        let mut header = Vec::new();
        reader.read_until(b'\n', &mut header).is_ok()
            && serde_json::from_slice::<Value>(&header).is_ok_and(|meta| {
                meta["type"] == "session_meta"
                    && meta["payload"]["id"].as_str() == Some(id)
                    && super::codex::is_guardian(&meta["payload"])
            })
    })
}

#[cfg(unix)]
pub(crate) fn group_writers(home: &Path, pid: u32) -> Result<GroupWriters, String> {
    let home = home.canonicalize().map_err(|e| e.to_string())?;
    let leader = process(pid).map_err(|e| e.to_string())?;
    if leader.group != pid {
        return Err("Terminal process group changed.".into());
    }
    let mut conversations = BTreeMap::new();
    let mut locks = writers().map_err(|e| e.to_string())?;
    locks.extend(client_writers(pid).map_err(|e| e.to_string())?);
    for lock in locks {
        let owner = match process(lock.pid) {
            Ok(owner) if owner.group == pid => owner,
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.to_string()),
        };
        let fds = fs::read_dir(format!("/proc/{}/fd", lock.pid)).map_err(|e| e.to_string())?;
        let mut paths = Vec::new();
        let mut held = None;
        for fd in fds {
            let fd = fd.map_err(|e| e.to_string())?;
            let Ok(path) = fs::read_link(fd.path()) else {
                continue;
            };
            let Ok(meta) = fs::metadata(fd.path()) else {
                continue;
            };
            if meta.ino() == lock.inode
                && descriptor_writer(&fd, lock.pid).map_err(|e| e.to_string())? == Some(lock)
            {
                held = Some(path.clone());
            }
            if meta.is_file()
                && path.starts_with(home.join("sessions"))
                && path.extension().is_some_and(|ext| ext == "jsonl")
            {
                paths.push(fd.path());
            }
        }
        let path = held.ok_or("Terminal writer changed during verification.")?;
        if path
            .parent()
            .and_then(Path::file_name)
            .is_none_or(|name| name != "thread-writer-locks")
        {
            continue;
        }
        if path.parent() != Some(home.join("thread-writer-locks").as_path())
            || path.extension().is_none_or(|ext| ext != "lock")
        {
            return Err("Terminal holds an unverified conversation writer.".into());
        }
        let id = path
            .file_stem()
            .and_then(|v| v.to_str())
            .ok_or("Invalid conversation writer.")?;
        let guardian = guardian_rollout(&paths, id);
        conversations.insert(id.to_owned(), (lock, owner, guardian));
    }
    Ok(GroupWriters {
        leader,
        conversations,
    })
}

/// Check the direct child of the connected legacy terminal host. Its exact
/// writer lock binds the process to the selected conversation.
pub(crate) fn legacy_group(
    home: &Path,
    id: &str,
    host: u32,
) -> Result<Option<GroupWriters>, String> {
    let Some(writer) = exact_writer(home, id)? else {
        return Ok(None);
    };
    if writer.parent != host || writer.group != writer.pid {
        return Ok(None);
    }
    let group = group_writers(home, writer.pid)?;
    if group.leader != writer
        || group
            .conversations
            .get(id)
            .is_none_or(|(_, owner, _)| owner != &writer)
        || group
            .conversations
            .iter()
            .any(|(key, (_, _, guardian))| key != id && !guardian)
    {
        return Ok(None);
    }
    Ok(Some(group))
}

#[cfg(unix)]
pub(crate) fn stop_legacy_writer(
    home: &Path,
    id: &str,
    host: u32,
    expected: &GroupWriters,
) -> Result<(), String> {
    signal_verified(expected, || {
        if legacy_group(home, id, host)?.as_ref() != Some(expected) {
            return Err("The managed terminal process or its conversation writers changed.".into());
        }
        Ok(())
    })
}

#[cfg(unix)]
fn signal_verified(
    expected: &GroupWriters,
    verify: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    // Pin the process before rechecking its identity and writers. A reused PID
    // can neither pass the recheck nor receive a signal through an old pidfd.
    // SAFETY: pidfd_open takes a process ID and flags and returns an owned fd.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, expected.leader.pid, 0u32) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: pidfd_open returned a fresh descriptor on success.
    let process = unsafe { OwnedFd::from_raw_fd(fd as _) };
    verify()?;
    // SAFETY: the owned pidfd targets the rechecked process with no signal payload.
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            process.as_raw_fd(),
            libc::SIGTERM,
            std::ptr::null::<libc::siginfo_t>(),
            0u32,
        )
    };
    if result < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

#[cfg(unix)]
fn interactive_args(args: &[u8]) -> bool {
    let mut args = args
        .split(|b| *b == 0)
        .skip(1)
        .filter(|arg| !arg.is_empty());
    while let Some(arg) = args.next() {
        match arg {
            b"-c"
            | b"--config"
            | b"--cd"
            | b"-C"
            | b"-m"
            | b"--model"
            | b"--profile"
            | b"--sandbox"
            | b"--ask-for-approval" => {
                if args.next().is_none() {
                    return false;
                }
            }
            b"--" => return true,
            b"--approve-for-me" | b"--no-daemon" | b"--no-alt-screen" | b"--full-auto" => {}
            b"resume" | b"fork" => return !args.any(|arg| arg.starts_with(b"--remote")),
            _ => return false,
        }
    }
    true
}

#[cfg(unix)]
fn no_children(proc: &Path) -> bool {
    fs::read_dir(proc.join("task")).is_ok_and(|mut tasks| {
        tasks.all(|entry| {
            entry.is_ok_and(|entry| {
                fs::read_to_string(entry.path().join("children"))
                    .is_ok_and(|children| children.trim().is_empty())
            })
        })
    })
}

#[cfg(unix)]
fn zombie(proc: &Path) -> bool {
    fs::read_to_string(proc.join("stat")).is_ok_and(|stat| {
        stat.rsplit_once(") ")
            .is_some_and(|(_, state)| state.starts_with("Z "))
    })
}

pub(crate) fn exited(expected: &Process) -> bool {
    #[cfg(unix)]
    return match process(expected.pid) {
        // A terminal owner may reap its child later. A zombie has already
        // exited and cannot hold descriptors or resume work.
        Ok(now) => {
            now.started != expected.started || zombie(Path::new(&format!("/proc/{}", expected.pid)))
        }
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    #[cfg(windows)]
    {
        let _ = expected;
        false
    }
}

#[cfg(unix)]
fn interactive_client(binary: &Path, source: &SourceConfig, writer: &Process) -> Option<PathBuf> {
    if writer.pid == std::process::id()
        || writer.pid != writer.group
        || super::codex::daemon_pid(&source.home) == Some(writer.pid)
    {
        return None;
    }
    let proc = PathBuf::from(format!("/proc/{}", writer.pid));
    let configured = if binary.components().count() == 1 {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join(binary))
            .find(|path| path.is_file())?
    } else {
        binary.to_owned()
    };
    let executable = fs::read_link(proc.join("exe")).ok()?;
    if (executable != configured.canonicalize().ok()?
        && executable != Path::new("/usr/lib/openai-codex/bin/codex"))
        || !fs::read_link(proc.join("fd/0"))
            .ok()?
            .starts_with("/dev/pts")
    {
        return None;
    }
    let args = fs::read(proc.join("cmdline")).ok()?;
    if !interactive_args(&args) {
        return None;
    }
    Some(proc)
}

/// A finished child may retain a lock with no open rollout. This is a Stop-only
/// inventory. Do not infer runtime status from the presence of a lock.
pub(crate) fn locked_ids(home: &Path) -> Result<Vec<String>, String> {
    writer_ids(home, false)
}

pub(crate) fn writer_ids(home: &Path, include_guardians: bool) -> Result<Vec<String>, String> {
    #[cfg(windows)]
    let _ = include_guardians;
    let entries = match std::fs::read_dir(home.join("thread-writer-locks")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        let Some(id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".lock"))
        else {
            continue;
        };
        let file = match OpenOptions::new().read(true).no_follow().open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.to_string()),
        };
        match fs2::FileExt::try_lock_shared(&file) {
            Ok(()) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error.to_string()),
        }
        #[cfg(unix)]
        if !include_guardians
            && let Ok(Some(writer)) = exact_writer(home, id)
            && let Ok(fds) = fs::read_dir(format!("/proc/{}/fd", writer.pid))
        {
            let sessions = home
                .join("sessions")
                .canonicalize()
                .map_err(|e| e.to_string());
            let paths: Vec<_> = fds
                .flatten()
                .filter_map(|fd| {
                    let path = fs::read_link(fd.path()).ok()?;
                    (sessions.as_ref().is_ok_and(|dir| path.starts_with(dir))
                        && path.extension().is_some_and(|ext| ext == "jsonl")
                        && fs::metadata(fd.path()).is_ok_and(|meta| meta.is_file()))
                    .then(|| fd.path())
                })
                .collect();
            if guardian_rollout(&paths, id) {
                continue;
            }
        }
        ids.push(id.to_owned());
    }
    Ok(ids)
}

/// Per-source, append-only rollout cursors. Only keep currently observed writers.
#[derive(Default)]
pub(crate) struct Rollouts {
    #[cfg(unix)]
    cursors: BTreeMap<(Writer, String), Cursor>,
}

impl Rollouts {
    #[cfg(unix)]
    pub(crate) fn snapshot(&mut self, source: &SourceConfig) -> BTreeMap<SessionKey, Observation> {
        observe_writers(source, writers, self)
    }

    #[cfg(windows)]
    pub(crate) fn snapshot(&mut self, _: &SourceConfig) -> BTreeMap<SessionKey, Observation> {
        BTreeMap::new()
    }
}

#[cfg(unix)]
fn observe_writers(
    source: &SourceConfig,
    scan: impl Fn() -> std::io::Result<HashSet<Writer>>,
    rollouts: &mut Rollouts,
) -> BTreeMap<SessionKey, Observation> {
    let mut previous = std::mem::take(&mut rollouts.cursors);
    let Ok(locks) = source.home.join("thread-writer-locks").canonicalize() else {
        return BTreeMap::new();
    };
    let Ok(sessions) = source.home.join("sessions").canonicalize() else {
        return BTreeMap::new();
    };
    let Ok(writers_before) = scan() else {
        return BTreeMap::new();
    };

    let mut by_pid = BTreeMap::<_, Vec<_>>::new();
    for writer in writers_before {
        by_pid.entry(writer.pid).or_default().push(writer);
    }
    let mut observed = Vec::new();
    for (pid, held) in by_pid {
        let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        let mut lock_files = Vec::new();
        let mut rollouts = Vec::new();
        for entry in fds.flatten() {
            let Ok(path) = fs::read_link(entry.path()) else {
                continue;
            };
            if path.parent() == Some(locks.as_path())
                && let Some(id) = path.file_stem().and_then(|name| name.to_str())
                && path
                    .extension()
                    .is_some_and(|extension| extension == "lock")
                && let Ok(info) = fs::read_to_string(
                    Path::new(&format!("/proc/{pid}/fdinfo")).join(entry.file_name()),
                )
                && let Some(writer) = info
                    .lines()
                    .filter_map(|line| Writer::parse(line.strip_prefix("lock:")?))
                    .find(|writer| held.contains(writer))
            {
                lock_files.push((id.to_owned(), writer));
            } else if path.starts_with(&sessions)
                && path
                    .extension()
                    .is_some_and(|extension| extension == "jsonl")
            {
                rollouts.push((entry.path(), path));
            }
        }
        for (id, writer) in lock_files {
            let suffix = format!("-{id}");
            let Some((status, cursor)) = rollouts.iter().find_map(|(fd, path)| {
                let name = path.file_stem()?.to_str()?;
                let thread_name = name.split_once('_').map_or(name, |(thread, _)| thread);
                if !name.starts_with("rollout-") || !thread_name.ends_with(&suffix) {
                    return None;
                }
                read_rollout(fd, path, &id, previous.remove(&(writer, id.clone())))
            }) else {
                continue;
            };
            observed.push((writer, id, status, cursor));
        }
    }

    // A writer may close or move to another process while we read its rollout.
    let Ok(writers_after) = scan() else {
        return BTreeMap::new();
    };
    observed
        .into_iter()
        .filter(|(writer, _, _, _)| writers_after.contains(writer))
        .map(|(writer, native_id, status, cursor)| {
            rollouts.cursors.insert((writer, native_id.clone()), cursor);
            (
                SessionKey {
                    provider: ProviderId("codex".into()),
                    source_id: source.id.clone(),
                    native_id,
                },
                status,
            )
        })
        .collect()
}

// Linux attributes standalone writers to a process via /proc. Without that evidence
// Windows can report app-server and hosted activity, but must not signal a guessed PID.
#[cfg(windows)]
pub(crate) fn group_writers(_: &Path, _: u32) -> Result<GroupWriters, String> {
    Err("Standalone process ownership cannot be verified on Windows.".into())
}
#[cfg(windows)]
pub(crate) fn stop_legacy_writer(
    _: &Path,
    _: &str,
    _: u32,
    _: &GroupWriters,
) -> Result<(), String> {
    Err("Close the standalone Codex session in its original window.".into())
}
#[cfg(windows)]
pub(crate) fn rollout_time(timestamp: &str) -> Option<SystemTime> {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(SystemTime::from)
}

/// Only use the rollout named by Codex for this thread and contained in its sessions tree.
pub(crate) fn capture_rollout(home: &Path, path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    if !path.is_absolute() || !name.starts_with("rollout-") || !name.ends_with(".jsonl") {
        return None;
    }
    let parent = path.parent()?.canonicalize().ok()?;
    let sessions = home.canonicalize().ok()?.join("sessions");
    parent.starts_with(sessions).then(|| parent.join(name))
}

#[derive(Clone, Copy)]
pub(crate) struct RolloutCursor {
    identity: (u64, u64),
    offset: u64,
}

/// Read new complete rollout records. Advance past large tool records without holding their
/// contents in memory. The caller checkpoints the cursor only after saving eligibility.
pub(crate) fn capture_starts(
    path: &Path,
    id: &str,
    after: SystemTime,
    through: SystemTime,
    cursor: Option<RolloutCursor>,
) -> Option<(BTreeSet<String>, RolloutCursor)> {
    let mut file = OpenOptions::new().read(true).no_follow().open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let identity = crate::platform::file_identity(&file).ok()?;
    let mut offset = match cursor {
        Some(cursor) if cursor.identity == identity && cursor.offset <= metadata.len() => {
            cursor.offset
        }
        Some(_) => return None,
        None => {
            let mut header = Vec::new();
            let count = BufReader::new((&mut file).take(READ_LIMIT))
                .read_until(b'\n', &mut header)
                .ok()?;
            if header.last() != Some(&b'\n') {
                return None;
            }
            let meta: Value = serde_json::from_slice(&header).ok()?;
            if meta["type"] != "session_meta"
                || meta["payload"]["id"].as_str() != Some(id)
                || super::codex::is_guardian(&meta["payload"])
            {
                return None;
            }
            count as u64
        }
    };

    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut reader = BufReader::new(file.take(metadata.len().checked_sub(offset)?));
    let mut turns = BTreeSet::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let count = reader
            .by_ref()
            .take(READ_LIMIT)
            .read_until(b'\n', &mut line)
            .ok()?;
        if count == 0 {
            break;
        }
        if line.last() != Some(&b'\n') {
            // A large complete line can be skipped. Preserve the offset of a partial line.
            let mut skipped = count as u64;
            loop {
                let remainder = reader.fill_buf().ok()?;
                if remainder.is_empty() {
                    break;
                }
                if let Some(newline) = remainder.iter().position(|&byte| byte == b'\n') {
                    reader.consume(newline + 1);
                    offset += skipped + (newline + 1) as u64;
                    break;
                }
                skipped += remainder.len() as u64;
                let consumed = remainder.len();
                reader.consume(consumed);
            }
            continue;
        }
        // Validate every record, but avoid materializing tool responses and
        // other large JSON trees that cannot carry task-start evidence.
        #[derive(serde::Deserialize)]
        struct Envelope<'a> {
            #[serde(borrow, rename = "type")]
            kind: Option<&'a serde_json::value::RawValue>,
        }
        let envelope: Envelope<'_> = serde_json::from_slice(&line).ok()?;
        let kind = envelope.kind.map(|k| k.get()).unwrap_or_default();
        if kind != r#""event_msg""# && !kind.contains('\\') {
            offset += count as u64;
            continue;
        }
        let event: Value = serde_json::from_slice(&line).ok()?;
        let payload = &event["payload"];
        if event["type"] == "event_msg"
            && payload["type"] == "task_started"
            && let (Some(turn_id), Some(timestamp), Some(started_at)) = (
                payload["turn_id"].as_str().filter(|id| !id.is_empty()),
                event["timestamp"].as_str().and_then(rollout_time),
                payload["started_at"].as_u64(),
            )
            && let Some(earliest_start) = UNIX_EPOCH.checked_add(Duration::from_secs(started_at))
            && earliest_start <= timestamp
        {
            if timestamp > through {
                // The native writer appended between the clock and the file size sample.
                break;
            }
            // Codex timestamps the envelope when its writer flushes it. A delayed write
            // can cross an enablement boundary. Only the payload gives the start time, at
            // second precision, so a second overlapping the boundary grants no eligibility.
            if after < earliest_start {
                turns.insert(turn_id.to_owned());
            }
        }
        offset += count as u64;
    }
    Some((turns, RolloutCursor { identity, offset }))
}

#[cfg(unix)]
pub(crate) fn rollout_time(timestamp: &str) -> Option<SystemTime> {
    // Codex serializes envelope timestamps in UTC to milliseconds.
    let (date, fractional) = timestamp.split_once('.')?;
    let millis = fractional.strip_suffix('Z')?;
    if date.len() != 19 || millis.len() != 3 || !millis.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let date = CString::new(date).ok()?;
    // SAFETY: libc initializes and reads a valid tm and the date is NUL terminated.
    let seconds = unsafe {
        let mut parsed: libc::tm = std::mem::zeroed();
        let end = libc::strptime(date.as_ptr(), c"%Y-%m-%dT%H:%M:%S".as_ptr(), &mut parsed);
        if end.is_null() || *end != 0 {
            return None;
        }
        libc::timegm(&mut parsed)
    };
    UNIX_EPOCH
        .checked_add(Duration::from_secs(u64::try_from(seconds).ok()?))?
        .checked_add(Duration::from_millis(millis.parse().ok()?))
}

#[cfg(unix)]
struct Cursor {
    identity: (u64, u64),
    modified: SystemTime,
    len: u64,
    offset: u64,
    turn: Turn,
}

#[cfg(unix)]
fn read_rollout(
    fd: &Path,
    path: &Path,
    id: &str,
    previous: Option<Cursor>,
) -> Option<(Observation, Cursor)> {
    let mut file = OpenOptions::new().read(true).no_follow().open(path).ok()?;
    let metadata = file.metadata().ok()?;
    let held = fs::metadata(fd).ok()?;
    if !metadata.is_file() || (metadata.dev(), metadata.ino()) != (held.dev(), held.ino()) {
        return None;
    }

    let mut header = Vec::new();
    BufReader::new((&mut file).take(READ_LIMIT))
        .read_until(b'\n', &mut header)
        .ok()?;
    let meta: Value = serde_json::from_slice(&header).ok()?;
    if meta["type"] != "session_meta"
        || meta["payload"]["id"].as_str() != Some(id)
        || super::codex::is_guardian(&meta["payload"])
    {
        return None;
    }

    let identity = (metadata.dev(), metadata.ino());
    let len = metadata.len();
    let modified = metadata.modified().ok()?;
    let previous = previous.filter(|old| {
        old.identity == identity && (len > old.len || (len == old.len && modified == old.modified))
    });
    let (mut turn, mut offset) = if let Some(old) = previous {
        (old.turn, old.offset)
    } else {
        (Turn::default(), 0)
    };

    // On cold start, widen the tail only until we find a turn boundary.
    // After that, resume at the last complete record, including after a partial write.
    let mut window = READ_LIMIT;
    loop {
        let start = if offset == 0 {
            len.saturating_sub(window)
        } else {
            offset
        };
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut reader = BufReader::new((&mut file).take(len - start));
        let skipped = if offset == 0 && start > 0 {
            reader.skip_until(b'\n').ok()? as u64
        } else {
            0
        };
        let consumed = turn.consume(reader)?;
        if turn.known || start == 0 || offset != 0 {
            offset = start + skipped + consumed;
            break;
        }
        window = window.saturating_mul(2);
    }
    Some((
        turn.observation()?,
        Cursor {
            identity,
            modified,
            len,
            offset,
            turn,
        },
    ))
}

#[cfg(any(unix, test))]
const ASYNC_INPUT: &str = "request_user_input_async";

#[cfg(any(unix, test))]
fn collect_question_replies(payload: &Value, pending: &mut [Question]) {
    for part in payload["content"].as_array().into_iter().flatten() {
        if part["type"] != "input_text" {
            continue;
        }
        let Some(body) = part["text"]
            .as_str()
            .and_then(|text| {
                text.trim()
                    .strip_prefix("<send_user_message_question_reply>")
            })
            .and_then(|text| text.strip_suffix("</send_user_message_question_reply>"))
        else {
            continue;
        };
        let Ok(items) = serde_json::from_str::<Vec<Value>>(body) else {
            continue;
        };
        for item in items {
            let Some(raw) = item["questionItemId"].as_str() else {
                continue;
            };
            let Ok((tool, id, index)) = serde_json::from_str::<(String, String, usize)>(raw) else {
                continue;
            };
            if tool == ASYNC_INPUT
                && item["answer"].is_string()
                && let Some(question) = pending.iter_mut().find(|q| q.id == id && q.asynchronous)
            {
                question.unanswered.remove(&index);
            }
        }
    }
}

#[cfg(any(unix, test))]
struct Question {
    id: String,
    asynchronous: bool,
    accepted: bool,
    unanswered: HashSet<usize>,
}

#[cfg(any(unix, test))]
#[derive(Default)]
struct Turn {
    known: bool,
    active: bool,
    pending: Vec<Question>,
}

#[cfg(any(unix, test))]
impl Turn {
    fn consume(&mut self, mut reader: impl BufRead) -> Option<u64> {
        let mut line = Vec::new();
        let mut consumed = 0;
        loop {
            line.clear();
            reader.read_until(b'\n', &mut line).ok()?;
            if line.last() != Some(&b'\n') {
                return Some(consumed);
            }
            consumed += line.len() as u64;
            let Ok(row) = serde_json::from_slice::<Value>(&line) else {
                // An incomplete history cannot establish a status until the next boundary.
                *self = Self::default();
                continue;
            };
            let payload = &row["payload"];
            match (row["type"].as_str(), payload["type"].as_str()) {
                (Some("session_meta"), _)
                | (Some("event_msg"), Some("task_complete" | "turn_aborted" | "task_started")) => {
                    self.known = true;
                    self.active = payload["type"] == "task_started";
                    self.pending.clear();
                }
                _ if !self.active => {}
                (Some("response_item"), Some("message")) if payload["role"] == "user" => {
                    collect_question_replies(payload, &mut self.pending);
                    self.pending.retain(|q| !q.unanswered.is_empty());
                }
                (Some("response_item"), Some("function_call"))
                    if payload["name"] == "request_user_input"
                        || payload["name"] == ASYNC_INPUT =>
                {
                    let id = payload["call_id"].as_str()?;
                    let asynchronous = payload["name"] == ASYNC_INPUT;
                    let count = if asynchronous {
                        payload["arguments"]
                            .as_str()
                            .and_then(|args| serde_json::from_str::<Value>(args).ok())
                            .and_then(|args| args["questions"].as_array().map(Vec::len))
                            .unwrap_or_default()
                    } else {
                        1
                    };
                    if count > 0 && !self.pending.iter().any(|q| q.id == id) {
                        self.pending.push(Question {
                            id: id.into(),
                            asynchronous,
                            accepted: !asynchronous,
                            unanswered: (0..count).collect(),
                        });
                    }
                }
                (Some("retained_context"), Some("verified_answer"))
                | (Some("response_item"), Some("function_call_output"))
                    if !self.pending.is_empty() =>
                {
                    let Some(id) = payload["call_id"].as_str() else {
                        continue;
                    };
                    self.pending.retain_mut(|q| {
                        if q.id != id {
                            return true;
                        }
                        // Async output confirms delivery. The user answers separately.
                        q.accepted = q.asynchronous
                            && payload["type"] == "function_call_output"
                            && payload["output"]
                                .as_str()
                                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                                .is_some_and(|v| v["accepted"] == true);
                        q.accepted
                    });
                }
                _ => {}
            }
        }
    }

    fn observation(&self) -> Option<Observation> {
        if !self.known {
            return None;
        }
        if !self.active {
            return Some(Observation::status(RuntimeStatus::Idle));
        }
        let Some(question) = self.pending.iter().rev().find(|q| q.accepted) else {
            return Some(Observation::status(RuntimeStatus::Running));
        };
        let id = &question.id;
        Some(Observation {
            status: RuntimeStatus::Waiting {
                approval: false,
                input: true,
            },
            request_id: (!id.is_empty()
                && id.len() <= MAX_REQUEST_ID
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
            .then(|| id.clone()),
        })
    }
}

#[cfg(test)]
fn rollout_status(tail: &[u8]) -> Option<Observation> {
    let mut turn = Turn::default();
    turn.consume(tail)?;
    turn.observation()
}

#[cfg(test)]
mod tests {
    use super::*;

    const STARTED: &str = r#"{"type":"event_msg","payload":{"type":"task_started"}}"#;
    const QUESTION: &str = r#"{"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"ask"}}"#;
    const SECOND_QUESTION: &str = r#"{"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"ask-again"}}"#;
    const ANSWER: &str =
        r#"{"type":"retained_context","payload":{"type":"verified_answer","call_id":"ask"}}"#;
    const OUTPUT: &str =
        r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"ask"}}"#;
    const ABORTED: &str = r#"{"type":"event_msg","payload":{"type":"turn_aborted"}}"#;
    const WAITING: RuntimeStatus = RuntimeStatus::Waiting {
        approval: false,
        input: true,
    };

    #[cfg(unix)]
    #[test]
    fn reviewed_cli_excludes_shared_or_noninteractive_services() {
        assert!(interactive_args(b"codex\0-c\0check_for_update_on_startup=false\0--cd\0/work\0--no-daemon\0resume\0selected\0"));
        assert!(interactive_args(
            b"codex\0-c\0check_for_update_on_startup=false\0--approve-for-me\0--\0prompt\0"
        ));
        for mode in [
            "daemon",
            "app-server",
            "exec",
            "--remote",
            "mcp-server",
            "unknown",
        ] {
            assert!(!interactive_args(
                format!("codex\0-c\0check=false\0{mode}\0").as_bytes()
            ));
        }
    }

    fn async_call() -> Value {
        serde_json::json!({"type":"response_item","payload":{
            "type":"function_call","name":"request_user_input_async","call_id":"ask",
            "arguments":r#"{"questions":[{"title":"One?"},{"title":"Two?"}]}"#
        }})
    }

    const ACCEPTED: &str = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"ask","output":"{\"accepted\":true}"}}"#;

    fn reply(id: &str, index: usize) -> Value {
        let item = serde_json::json!(["request_user_input_async", id, index]);
        let answers = serde_json::json!([{"questionItemId":item.to_string(),"answer":"Yes"}]);
        serde_json::json!({"type":"response_item","payload":{
            "type":"message","role":"user","content":[{"type":"input_text",
            "text":format!("<send_user_message_question_reply>\n{answers}\n</send_user_message_question_reply>")}]
        }})
    }

    #[test]
    fn async_questions_wait_for_each_matching_reply() {
        let call = async_call();
        let accepted = ACCEPTED;
        let observe =
            |tail: &str| rollout_status(format!("{STARTED}\n{call}\n{tail}\n").as_bytes()).unwrap();
        assert_eq!(observe(OUTPUT).status, RuntimeStatus::Running);
        assert_eq!(observe(accepted).status, WAITING);
        assert_eq!(
            observe(&format!("{accepted}\n{ANSWER}")).status,
            RuntimeStatus::Running
        );
        let partial = format!(
            "{accepted}\n{}\n{}\n{}",
            reply("ask", 1),
            reply("ask", 1),
            reply("other", 0)
        );
        assert_eq!(observe(&partial).request_id.as_deref(), Some("ask"));
        assert_eq!(
            observe(&format!("{partial}\n{}", reply("ask", 0))).status,
            RuntimeStatus::Running
        );
        assert_eq!(
            observe(&format!("{partial}\n{ABORTED}")).status,
            RuntimeStatus::Idle
        );
    }

    #[cfg(unix)]
    #[test]
    fn long_turn_survives_cold_start_partial_replies_and_file_replacement() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let header = r#"{"type":"session_meta","payload":{"id":"one"}}"#;
        let call = async_call();
        let accepted = ACCEPTED;
        let padding = serde_json::json!({"type":"response_item","payload":{"type":"message","role":"assistant","text":"x".repeat(READ_LIMIT as usize)}});
        fs::write(
            &path,
            format!("{header}\n{STARTED}\n{call}\n{accepted}\n{padding}\n"),
        )
        .unwrap();
        let read = |cursor| read_rollout(&path, &path, "one", cursor).unwrap();
        let (waiting, cursor) = read(None);
        assert_eq!(waiting.status, WAITING);
        let offset = cursor.offset;
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        write!(file, "{}\n{}", reply("ask", 1), reply("ask", 0)).unwrap();
        let (partial, cursor) = read(Some(cursor));
        assert_eq!(partial, waiting);
        assert_eq!(
            cursor.offset,
            offset + reply("ask", 1).to_string().len() as u64 + 1
        );
        writeln!(file).unwrap();
        let (answered, cursor) = read(Some(cursor));
        assert_eq!(answered.status, RuntimeStatus::Running);
        assert_eq!(cursor.offset, file.metadata().unwrap().len());
        writeln!(file, "{QUESTION}").unwrap();
        let (again, cursor) = read(Some(cursor));
        assert_eq!(again.status, WAITING);
        fs::write(&path, format!("{header}\n{STARTED}\n")).unwrap();
        let (truncated, cursor) = read(Some(cursor));
        assert_eq!(truncated.status, RuntimeStatus::Running);
        let replacement = dir.path().join("new.jsonl");
        fs::write(&replacement, format!("{header}\n{STARTED}\n{QUESTION}\n")).unwrap();
        fs::rename(replacement, &path).unwrap();
        assert_eq!(read(Some(cursor)).0.status, WAITING);
    }

    #[test]
    fn active_turn_transitions_follow_verified_history() {
        let observe =
            |events: &[&str]| rollout_status(format!("{}\n", events.join("\n")).as_bytes());
        let status = |events: &[&str]| observe(events).map(|event| event.status);
        assert_eq!(status(&[QUESTION]), None);
        assert_eq!(status(&[STARTED]), Some(RuntimeStatus::Running));
        assert_eq!(status(&[STARTED, QUESTION]), Some(WAITING));
        assert_eq!(
            status(&[STARTED, QUESTION, ANSWER]),
            Some(RuntimeStatus::Running)
        );
        assert_eq!(
            status(&[STARTED, QUESTION, OUTPUT]),
            Some(RuntimeStatus::Running)
        );
        assert_eq!(
            status(&[STARTED, QUESTION, ABORTED]),
            Some(RuntimeStatus::Idle)
        );
        assert_eq!(
            status(&[STARTED, QUESTION, ABORTED, STARTED]),
            Some(RuntimeStatus::Running)
        );
        let first = observe(&[STARTED, QUESTION]).unwrap();
        let second = observe(&[STARTED, QUESTION, ANSWER, SECOND_QUESTION]).unwrap();
        assert_eq!(first.status, second.status);
        assert_eq!(first.request_id.as_deref(), Some("ask"));
        assert_eq!(second.request_id.as_deref(), Some("ask-again"));
        assert_eq!(
            observe(&[STARTED, QUESTION, ANSWER, SECOND_QUESTION, SECOND_QUESTION]),
            Some(second)
        );
    }

    #[cfg(unix)]
    #[test]
    fn direct_writer_identifies_native_lock_without_rollout_and_checks_release() {
        let home = tempfile::tempdir().unwrap();
        let locks = home.path().join("thread-writer-locks");
        fs::create_dir(&locks).unwrap();
        let lock = fs::File::create(locks.join("selected.lock")).unwrap();
        let other = fs::File::create(locks.join("other.lock")).unwrap();
        // SAFETY: both native lock FDs are live and owned by this test.
        for file in [&lock, &other] {
            assert_eq!(
                unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
        }
        assert_eq!(
            exact_writer(home.path(), "selected").unwrap().unwrap().pid,
            std::process::id()
        );
        let mut held = locked_ids(home.path()).unwrap();
        held.sort();
        assert_eq!(held, ["other", "selected"]);
        // Concurrent tests may fork while this descriptor is open. Release the
        // lock explicitly so an inherited descriptor cannot keep it held.
        // SAFETY: the descriptor is live and owned by this test.
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) }, 0);
        drop(lock);
        assert_eq!(exact_writer(home.path(), "selected").unwrap(), None);
        assert!(exact_writer(home.path(), "other").unwrap().is_some());
        assert!(exact_writer(home.path(), "../other").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn snapshot_requires_a_held_lock_and_a_matching_open_rollout() {
        let home = tempfile::tempdir().unwrap();
        let source = SourceConfig {
            id: crate::domain::SourceId("local".into()),
            home: home.path().to_owned(),
        };
        let locks = source.home.join("thread-writer-locks");
        let sessions = source.home.join("sessions/2050/01/01");
        fs::create_dir_all(&locks).unwrap();
        fs::create_dir_all(&sessions).unwrap();
        let lock = fs::File::create(locks.join("one.lock")).unwrap();
        let path = sessions.join("rollout-2050-01-01T00-00-00-one.jsonl");
        let write = |id| {
            let meta = serde_json::json!({"type":"session_meta","payload":{"id":id}});
            fs::write(&path, format!("{meta}\n{STARTED}\n{QUESTION}\n")).unwrap();
        };
        let mut cache = Rollouts::default();
        let mut snapshot = |source: &SourceConfig| cache.snapshot(source);
        write("one");
        assert!(snapshot(&source).is_empty());
        // SAFETY: the file descriptor remains open while the test holds the lock.
        assert_eq!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        assert!(snapshot(&source).is_empty());
        let rollout = fs::File::open(&path).unwrap();
        let key = SessionKey {
            provider: ProviderId("codex".into()),
            source_id: source.id.clone(),
            native_id: "one".into(),
        };
        let observed = snapshot(&source);
        let observation = observed.get(&key).unwrap();
        assert_eq!(observation.status, WAITING);
        assert_eq!(observation.request_id.as_deref(), Some("ask"));
        write("two");
        assert!(snapshot(&source).is_empty());
        write("one");
        drop(lock);
        assert!(snapshot(&source).is_empty());
        drop(rollout);
    }
}

pub(crate) mod move_client;
