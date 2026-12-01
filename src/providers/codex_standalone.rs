//! Read activity from live local Codex writers outside the shared app server.
use crate::{
    config::SourceConfig,
    domain::{ProviderId, RuntimeStatus, SessionKey},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    ffi::CString,
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const READ_LIMIT: u64 = 1024 * 1024;
const MAX_REQUEST_ID: usize = 256;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Observation {
    pub status: RuntimeStatus,
    pub request_id: Option<String>,
}

impl Observation {
    fn status(status: RuntimeStatus) -> Self {
        Self {
            status,
            request_id: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Writer {
    pid: u32,
    major: u32,
    minor: u32,
    inode: u64,
}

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

fn writers() -> std::io::Result<HashSet<Writer>> {
    Ok(fs::read_to_string("/proc/locks")?
        .lines()
        .filter_map(Writer::parse)
        .collect())
}

pub(crate) fn snapshot(source: &SourceConfig) -> BTreeMap<SessionKey, Observation> {
    let Ok(locks) = source.home.join("thread-writer-locks").canonicalize() else {
        return BTreeMap::new();
    };
    let Ok(sessions) = source.home.join("sessions").canonicalize() else {
        return BTreeMap::new();
    };
    let Ok(writers_before) = writers() else {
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
            let Some(status) = rollouts.iter().find_map(|(fd, path)| {
                let name = path.file_stem()?.to_str()?;
                let thread_name = name.split_once('_').map_or(name, |(thread, _)| thread);
                if !name.starts_with("rollout-") || !thread_name.ends_with(&suffix) {
                    return None;
                }
                read_rollout(fd, path, &id)
            }) else {
                continue;
            };
            observed.push((writer, id, status));
        }
    }

    // A writer may close or move to another process while we read its rollout.
    let Ok(writers_after) = writers() else {
        return BTreeMap::new();
    };
    observed
        .into_iter()
        .filter(|(writer, _, _)| writers_after.contains(writer))
        .map(|(_, native_id, status)| {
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
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let identity = (metadata.dev(), metadata.ino());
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

fn rollout_time(timestamp: &str) -> Option<SystemTime> {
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

fn read_rollout(fd: &Path, path: &Path, id: &str) -> Option<Observation> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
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

    let start = metadata.len().saturating_sub(READ_LIMIT);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    file.take(READ_LIMIT).read_to_end(&mut tail).ok()?;
    if start != 0 {
        // The window can begin in the middle of a record.
        let first_newline = tail.iter().position(|&byte| byte == b'\n')?;
        rollout_status(&tail[first_newline + 1..])
    } else {
        rollout_status(&tail)
    }
}

fn rollout_status(tail: &[u8]) -> Option<Observation> {
    // Ignore the final line while the writer is still appending it.
    let last_newline = tail.iter().rposition(|&byte| byte == b'\n')?;
    let mut resolved = HashSet::new();
    let mut current = Observation::status(RuntimeStatus::Running);
    for line in tail[..last_newline].rsplit(|&byte| byte == b'\n') {
        let row: Value = serde_json::from_slice(line).ok()?;
        let payload = &row["payload"];
        let kind = payload["type"].as_str();
        match (row["type"].as_str(), kind) {
            (Some("event_msg"), Some("task_complete" | "turn_aborted")) => {
                return Some(Observation::status(RuntimeStatus::Idle));
            }
            (Some("event_msg"), Some("task_started")) => {
                return Some(current);
            }
            (Some("retained_context"), Some("verified_answer"))
            | (Some("response_item"), Some("function_call_output")) => {
                if let Some(id) = payload["call_id"].as_str() {
                    resolved.insert(id.to_owned());
                }
            }
            (Some("response_item"), Some("function_call"))
                if payload["name"] == "request_user_input" =>
            {
                let id = payload["call_id"].as_str()?;
                // The first unresolved request in this reverse scan is the newest.
                if current.status == RuntimeStatus::Running && !resolved.contains(id) {
                    current.status = RuntimeStatus::Waiting {
                        approval: false,
                        input: true,
                    };
                    current.request_id = (!id.is_empty()
                        && id.len() <= MAX_REQUEST_ID
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
                    .then(|| id.to_owned());
                }
            }
            (Some("session_meta"), _) => return Some(Observation::status(RuntimeStatus::Idle)),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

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
