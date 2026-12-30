//! Version-pinned profile provenance from native rollout metadata only.
use crate::platform::TracrOpenOptions;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::{self, BufRead, BufReader, Read},
    path::Path,
    time::Duration,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    #[default]
    Unknown,
    Legacy,
    Workspace,
    ReadOnly,
}
impl Profile {
    pub fn label(self) -> &'static str {
        match self {
            Self::Workspace => "Workspace",
            Self::ReadOnly => "Read only",
            Self::Legacy => "Legacy permissions",
            Self::Unknown => "Unverified",
        }
    }
    pub fn from_native(value: &Value) -> Result<Self, String> {
        if value.is_null() {
            return Ok(Self::Legacy);
        }
        let object = value
            .as_object()
            .ok_or("Cannot verify the recorded permission profile.")?;
        if object.keys().any(|k| k != "id" && k != "extends") || !value["extends"].is_null() {
            return Err("This permission profile has unsupported inheritance or fields. Only the built-in Workspace and Read only profiles are supported.".into());
        }
        match value["id"].as_str() {
            Some(":workspace") => Ok(Self::Workspace),
            Some(":read-only") => Ok(Self::ReadOnly),
            Some(id) => Err(format!(
                "Permission profile {id:?} is not supported for relinking. Built-in Workspace and Read only profiles are supported; custom and full-access profiles are not yet supported."
            )),
            None => Err("The recorded permission profile has no valid identity.".into()),
        }
    }
}

/// Selected metadata only. In particular, never retain prompts or thread instructions.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub active_permission_profile: Value,
    pub permission_profile: Value,
    pub model: Value,
    pub model_provider_id: Value,
    pub approval_policy: Value,
    pub approvals_reviewer: Value,
    pub cwd: Value,
    pub runtime_workspace_roots: Value,
}
impl Settings {
    /// The concrete unnamed workspace policy emitted by Codex 0.174. Require the
    /// full policy, including the read-only exceptions, before accepting a new name.
    pub(crate) fn standard_workspace(&self, cwd: &Path) -> bool {
        use serde_json::json;
        if self.cwd != json!(cwd) || self.runtime_workspace_roots != json!([cwd]) {
            return false;
        }
        let special =
            |kind, access| json!({"path":{"type":"special","value":{"kind":kind}},"access":access});
        let mut entries = vec![
            special("root", "read"),
            json!({"path":{"type":"path","path":cwd},"access":"write"}),
            special("slash_tmp", "write"),
            special("tmpdir", "write"),
        ];
        for name in [".git", ".agents", ".codex", ".aws"] {
            entries.push(json!({"path":{"type":"path","path":cwd.join(name)},"access":"read","missing_path_behavior":"skip"}));
        }
        let mut policy = self.permission_profile.clone();
        let Some(actual) = policy
            .pointer_mut("/file_system/entries")
            .and_then(Value::as_array_mut)
        else {
            return false;
        };
        // Codex may repeat a protected path (for example .codex). Only exact
        // duplicates of recognized rules can be removed from this comparison.
        let mut seen = vec![false; entries.len()];
        actual.retain(
            |entry| match entries.iter().position(|expected| expected == entry) {
                Some(index) => !std::mem::replace(&mut seen[index], true),
                None => true,
            },
        );
        policy
            == json!({"type":"managed","network":"restricted","file_system":{"type":"restricted","entries":entries}})
    }
}
#[derive(Deserialize)]
struct Identity {
    id: String,
}
#[derive(Deserialize)]
struct Record<'a> {
    #[serde(rename = "type")]
    kind: String,
    #[serde(borrow)]
    payload: &'a serde_json::value::RawValue,
}
#[derive(Deserialize)]
struct EventKind {
    #[serde(rename = "type")]
    kind: String,
}
#[derive(Deserialize)]
struct AppliedSettings {
    thread_id: Option<String>,
    thread_settings: Settings,
}
fn decode<T: serde::de::DeserializeOwned>(
    value: &serde_json::value::RawValue,
) -> Result<T, String> {
    serde_json::from_str(value.get())
        .map_err(|_| "Session permission metadata is malformed.".into())
}

// Present exactly one JSONL record to serde. The normal path uses the
// fast borrowed decoder. For long lines stream the rest, skipping content,
// images and tool output with serde's IgnoredAny rather than a RawValue.
struct Line<'a, R>(&'a mut R, bool);
impl<R: BufRead> Read for Line<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.1 {
            return Ok(0);
        }
        let buf = self.0.fill_buf()?;
        let buf = &buf[..buf.len().min(out.len())];
        let n = match buf.iter().position(|b| *b == b'\n') {
            Some(pos) => {
                self.1 = true;
                pos + 1
            }
            None => buf.len(),
        };
        out[..n].copy_from_slice(&buf[..n]);
        self.0.consume(n);
        Ok(n)
    }
}

#[derive(Deserialize)]
struct LargeRecord {
    #[serde(rename = "type")]
    kind: String,
    payload: LargePayload,
}
#[derive(Deserialize, Serialize)]
struct HistoryBase {
    thread_id: String,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct LargePayload {
    id: Option<String>,
    timestamp: Option<String>,
    parent_thread_id: Option<String>,
    attached_thread: Option<bool>,
    forked_from_id: Option<String>,
    history_base: Option<HistoryBase>,
    #[serde(rename = "type")]
    kind: Option<String>,
    thread_id: Option<String>,
    thread_settings: Option<Settings>,
    active_permission_profile: Value,
    permission_profile: Value,
    model: Value,
    model_provider_id: Value,
    approval_policy: Value,
    approvals_reviewer: Value,
    cwd: Value,
    runtime_workspace_roots: Value,
}
fn project_large(reader: impl Read) -> Result<Vec<u8>, String> {
    use serde_json::json;
    let LargeRecord { kind, payload: p } = serde_json::from_reader(reader)
        .map_err(|e| format!("Malformed large session record: {e}"))?;
    let payload = match kind.as_str() {
        "session_meta" => {
            json!({"id":p.id,"timestamp":p.timestamp,"parent_thread_id":p.parent_thread_id,
        "attached_thread":p.attached_thread,"forked_from_id":p.forked_from_id,"history_base":p.history_base})
        }
        "event_msg" => {
            json!({"type":p.kind,"thread_id":p.thread_id,"thread_settings":p.thread_settings})
        }
        "turn_context" => json!({"active_permission_profile":p.active_permission_profile,
            "permission_profile":p.permission_profile,"model":p.model,"model_provider_id":p.model_provider_id,
            "approval_policy":p.approval_policy,"approvals_reviewer":p.approvals_reviewer,
            "cwd":p.cwd,"runtime_workspace_roots":p.runtime_workspace_roots}),
        _ => Value::Null,
    };
    serde_json::to_vec(&json!({"type":kind,"payload":payload})).map_err(|e| e.to_string())
}

fn read_record(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    require_newline: bool,
) -> Result<bool, String> {
    const PREFIX: u64 = 1024 * 1024;
    line.clear();
    let size = reader
        .by_ref()
        .take(PREFIX)
        .read_until(b'\n', line)
        .map_err(|e| e.to_string())?;
    if size == 0 {
        return Ok(false);
    }
    let mut ended = line.last() == Some(&b'\n');
    if size as u64 == PREFIX && !ended {
        let mut rest = Line(reader, false);
        *line = project_large(line.as_slice().chain(&mut rest))?;
        ended = rest.1;
    }
    if require_newline && !ended {
        return Err("Incomplete rollout header.".into());
    }
    Ok(true)
}
pub(crate) fn rollout_header(reader: impl Read) -> Result<Value, String> {
    let mut line = Vec::new();
    read_record(&mut BufReader::new(reader), &mut line, true)?;
    serde_json::from_slice(&line).map_err(|e| format!("Invalid rollout metadata: {e}"))
}

fn parse_settings(reader: impl BufRead, id: &str, family: bool) -> Result<Settings, String> {
    let mut reader = reader;
    let mut owned = None;
    let mut owner_matches = false;
    let mut fallback = None;
    let mut identity = false;
    let mut line = Vec::new();
    while read_record(&mut reader, &mut line, false)? {
        let record: Record = serde_json::from_slice(&line).map_err(|_| {
            "Session metadata is malformed or still being written; refresh and retry.".to_owned()
        })?;
        match record.kind.as_str() {
            "session_meta" => {
                let meta: Identity = decode(record.payload)?;
                // Spawned children can embed their parent's history after their own
                // header. Family operations use only settings attributed to this child.
                if family && identity && meta.id != id {
                    owner_matches = false;
                    continue;
                }
                if meta.id != id {
                    return Err(
                        "Session metadata identity does not match the selected session.".into(),
                    );
                }
                identity = true;
            }
            "turn_context" => fallback = Some(decode::<Settings>(record.payload)?),
            "event_msg"
                if decode::<EventKind>(record.payload)?.kind == "thread_settings_applied" =>
            {
                let AppliedSettings {
                    thread_id,
                    thread_settings: settings,
                } = decode(record.payload)?;
                match thread_id.as_deref() {
                    Some(owner) if owner == id => {
                        owned = Some(settings.clone());
                        owner_matches = true;
                    }
                    Some(_) => owner_matches = false,
                    None if owner_matches => owned = Some(settings.clone()),
                    None => {}
                }
                fallback = if thread_id.as_deref().is_none_or(|owner| owner == id) {
                    Some(settings)
                } else {
                    None
                };
            }
            _ => {}
        }
    }
    if !identity {
        return Err("Session identity metadata is missing.".into());
    }
    owned
        .or(if family { None } else { fallback })
        .ok_or_else(|| "Cannot verify the session's recorded permission settings.".into())
}

fn open_history(home: &Path, path: &Path) -> io::Result<fs::File> {
    let path = fs::canonicalize(path)?;
    if !path.starts_with(home.join("sessions")) && !path.starts_with(home.join("archived_sessions"))
    {
        return Err(io::Error::other(
            "Session permission metadata is outside the configured Codex history directories.",
        ));
    }
    let file = fs::OpenOptions::new().read(true).no_follow().open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Session metadata is not a regular file."));
    }
    Ok(file)
}

// A UUIDv7 allocation and the first rollout record can straddle a second.
// Codex initially reports the former and on resume can report the latter.
// Capture only the timestamp independently attested by this thread's header.
pub(crate) fn resumed_creation(home: &Path, thread: &Value) -> Option<i64> {
    let id = thread["id"].as_str()?;
    if !crate::providers::codex::is_thread_id(id) || id.as_bytes()[14] != b'7' {
        return None;
    }
    let allocated = i64::from_str_radix(&id[..13].replace('-', ""), 16).ok()?;
    if thread["createdAt"].as_i64()? != allocated / 1000 {
        return None;
    }
    let path = Path::new(thread["path"].as_str()?);
    let file = open_history(&home.canonicalize().ok()?, path).ok()?;
    let record = rollout_header(file).ok()?;
    if record["type"] != "session_meta" || record["payload"]["id"] != id {
        return None;
    }
    let written =
        crate::providers::codex_standalone::rollout_time(record["payload"]["timestamp"].as_str()?)?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis();
    let written = i64::try_from(written).ok()?;
    (written / 1000 == allocated / 1000 + 1 && written - allocated < 1000).then_some(written / 1000)
}

fn open_rollout(home: &Path, plain: &Path, compressed: &Path) -> io::Result<(fs::File, bool)> {
    match open_history(home, plain) {
        Ok(file) => Ok((file, false)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            open_history(home, compressed).map(|file| (file, true))
        }
        Err(error) => Err(error),
    }
}

pub fn read(home: &Path, path: &Path, id: &str) -> Result<Profile, String> {
    Profile::from_native(&read_metadata(home, path, id, false)?.active_permission_profile)
}

pub(crate) fn child_settings(home: &Path, path: &Path, id: &str) -> Result<Settings, String> {
    read_metadata(home, path, id, true)
}

pub(crate) fn read_metadata(
    home: &Path,
    path: &Path,
    id: &str,
    family: bool,
) -> Result<Settings, String> {
    let home = fs::canonicalize(home).map_err(|e| e.to_string())?;
    let plain = match path.extension().and_then(|ext| ext.to_str()) {
        Some("jsonl") => path.to_path_buf(),
        Some("zst")
            if path.file_stem().is_some_and(|stem| {
                Path::new(stem)
                    .extension()
                    .is_some_and(|ext| ext == "jsonl")
            }) =>
        {
            path.with_extension("")
        }
        _ => {
            let file = open_history(&home, path)
                .map_err(|e| format!("Cannot read session permission metadata: {e}"))?;
            return parse_settings(BufReader::new(file), id, family);
        }
    };
    let compressed = plain.with_extension("jsonl.zst");
    let mut rollout = open_rollout(&home, &plain, &compressed);
    // Codex can replace one representation with the other between file lookups.
    for _ in 0..3 {
        if !rollout
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        rollout = open_rollout(&home, &plain, &compressed);
    }
    let (file, is_compressed) =
        rollout.map_err(|e| format!("Cannot read session permission metadata: {e}"))?;
    let fingerprint = |file: &fs::File| -> io::Result<_> {
        let meta = file.metadata()?;
        Ok((
            crate::platform::file_identity(file)?,
            meta.len(),
            meta.modified()?,
        ))
    };
    let before = fingerprint(&file).map_err(|e| e.to_string())?;
    let parsed = if is_compressed {
        let mut decoder = zstd::stream::read::Decoder::new(&file).map_err(|e| e.to_string())?;
        decoder.window_log_max(27).map_err(|e| e.to_string())?;
        parse_settings(BufReader::new(decoder), id, family)?
    } else {
        parse_settings(BufReader::new(&file), id, family)?
    };
    let (now, _) = open_rollout(&home, &plain, &compressed).map_err(|e| e.to_string())?;
    if before != fingerprint(&now).map_err(|e| e.to_string())? {
        return Err(
            "Session history changed while checking permissions. Refresh and retry.".into(),
        );
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(reader: impl BufRead, id: &str) -> Result<Profile, String> {
        Profile::from_native(&parse_settings(reader, id, false)?.active_permission_profile)
    }
    fn record(kind: &str, payload: Value) -> String {
        format!("{}\n", serde_json::json!({"type":kind,"payload":payload}))
    }
    fn header() -> String {
        record("session_meta", serde_json::json!({"id":"mine"}))
    }
    fn context(id: &str) -> String {
        record(
            "turn_context",
            serde_json::json!({"active_permission_profile":{"id":id}}),
        )
    }
    fn settings(owner: Value, profile: &str) -> String {
        record(
            "event_msg",
            serde_json::json!({"type":"thread_settings_applied","thread_id":owner,"thread_settings":{"active_permission_profile":{"id":profile}}}),
        )
    }
    #[test]
    fn large_not_monsters_records_preserve_later_settings() {
        let prefix = header() + r#"{"type":"response_item","payload":{"text":""#;
        for mib in [10, 15] {
            let input = prefix
                .as_bytes()
                .chain(io::repeat(b'x').take(mib * 1024 * 1024));
            let tail = String::from("\"}}\n") + &context(":workspace");
            assert_eq!(
                parse(BufReader::new(input.chain(tail.as_bytes())), "mine").unwrap(),
                Profile::Workspace
            );
        }
        let broken = prefix
            .as_bytes()
            .chain(io::repeat(b'x').take(10 * 1024 * 1024));
        assert!(parse(BufReader::new(broken), "mine").is_err());
    }
    #[test]
    fn history_over_256_mib_and_large_header() {
        let prefix = r#"{"type":"session_meta","payload":{"id":"mine","base_instructions":""#;
        let reader = prefix
            .as_bytes()
            .chain(io::repeat(b'x').take(10 * 1024 * 1024))
            .chain(&b"\"}}\n"[..]);
        assert_eq!(rollout_header(reader).unwrap()["payload"]["id"], "mine");
        let mut record = br#"{"type":"response_item","payload":{"text":""#.to_vec();
        record.resize(512 * 1024, b'x');
        record.extend_from_slice(b"\"}}\n");
        let header = header();
        let tail = context(":workspace");
        struct Repeat<'a>(&'a [u8], usize);
        impl Read for Repeat<'_> {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                if self.1 == 514 * self.0.len() {
                    return Ok(0);
                }
                let n = (&self.0[self.1 % self.0.len()..]).read(b)?;
                self.1 += n;
                Ok(n)
            }
        }
        let reader = header
            .as_bytes()
            .chain(Repeat(&record, 0))
            .chain(tail.as_bytes());
        assert_eq!(
            parse(BufReader::new(reader), "mine").unwrap(),
            Profile::Workspace
        );
    }
    #[test]
    fn resume_time_requires_matching_header_and_uuid_allocation() {
        let home = tempfile::tempdir().unwrap();
        let sessions = home.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        let path = sessions.join("rollout.jsonl");
        let id = "00000000-07ce-7000-8000-000000000000"; // 1998 ms
        let mut row = serde_json::json!({"id":id,"path":path,"createdAt":1});
        let write = |owner: &str, time: &str| {
            fs::write(
                &path,
                record(
                    "session_meta",
                    serde_json::json!({"id":owner,"timestamp":time}),
                ),
            )
            .unwrap()
        };
        write("other", "1970-01-01T00:00:02.003Z");
        assert_eq!(resumed_creation(home.path(), &row), None);
        write(id, "1970-01-01T00:00:03.003Z");
        assert_eq!(resumed_creation(home.path(), &row), None);
        write(id, "1970-01-01T00:00:02.003Z");
        assert_eq!(resumed_creation(home.path(), &row), Some(2));
        row["createdAt"] = Value::from(0);
        assert_eq!(resumed_creation(home.path(), &row), None);
    }

    #[test]
    fn reads_plain_and_compressed_rollouts_with_plain_precedence() {
        let home = tempfile::tempdir().unwrap();
        let sessions = home.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        let plain = sessions.join("rollout.jsonl");
        let compressed = plain.with_extension("jsonl.zst");
        let workspace = header() + &context(":workspace");
        let read_only = header() + &context(":read-only");
        fs::write(&plain, read_only).unwrap();
        fs::write(
            &compressed,
            zstd::stream::encode_all(workspace.as_bytes(), 0).unwrap(),
        )
        .unwrap();

        for path in [&plain, &compressed] {
            assert_eq!(read(home.path(), path, "mine"), Ok(Profile::ReadOnly));
        }
        fs::remove_file(&plain).unwrap();
        for path in [&plain, &compressed] {
            assert_eq!(read(home.path(), path, "mine"), Ok(Profile::Workspace));
        }
    }

    #[cfg(unix)]
    #[test]
    fn compressed_rollout_requires_valid_history_in_the_codex_home() {
        let home = tempfile::tempdir().unwrap();
        let archive = home.path().join("archived_sessions");
        fs::create_dir(&archive).unwrap();
        let plain = archive.join("rollout.jsonl");
        let compressed = plain.with_extension("jsonl.zst");
        let contents = header() + &context(":workspace");
        let encoded = zstd::stream::encode_all(contents.as_bytes(), 0).unwrap();
        fs::write(&compressed, &encoded).unwrap();

        assert!(
            read(home.path(), &plain, "other")
                .unwrap_err()
                .contains("identity")
        );
        fs::write(&plain, "invalid JSONL").unwrap();
        assert!(read(home.path(), &plain, "mine").is_err());
        fs::remove_file(&plain).unwrap();
        fs::write(&compressed, &encoded[..encoded.len() - 1]).unwrap();
        assert!(read(home.path(), &plain, "mine").is_err());

        let outside = home.path().join("outside.jsonl.zst");
        fs::write(&outside, encoded).unwrap();
        fs::remove_file(&compressed).unwrap();
        std::os::unix::fs::symlink(&outside, &compressed).unwrap();
        assert!(
            read(home.path(), &plain, "mine")
                .unwrap_err()
                .contains("outside")
        );
    }

    #[test]
    fn owned_settings_precedence_matches_native_and_does_not_accept_fallback() {
        let input = header()
            + &context(":read-only")
            + &settings("mine".into(), ":workspace")
            + &context("custom")
            + &settings(Value::Null, ":read-only")
            + &settings("foreign".into(), "custom")
            + &settings(Value::Null, "custom");
        assert_eq!(parse(input.as_bytes(), "mine").unwrap(), Profile::ReadOnly);
        assert!(parse((header() + &context("custom")).as_bytes(), "mine").is_err());
        assert!(parse((header() + &context(":workspace")).as_bytes(), "other").is_err());
    }
    #[test]
    fn child_settings_ignore_imported_parent_headers_and_unowned_settings() {
        let input = header()
            + &settings("mine".into(), ":read-only")
            + &record("session_meta", serde_json::json!({"id":"parent"}))
            + &settings("parent".into(), ":workspace")
            + &settings(Value::Null, ":workspace");
        assert_eq!(
            parse_settings(input.as_bytes(), "mine", true)
                .unwrap()
                .active_permission_profile["id"],
            ":read-only"
        );
        assert!(parse_settings(input.as_bytes(), "parent", true).is_err());
        assert!(
            parse_settings(
                (header() + &settings("parent".into(), ":workspace")).as_bytes(),
                "mine",
                true
            )
            .is_err()
        );
    }

    #[test]
    fn message_payloads_are_ignored_without_reading_their_fields() {
        let input = header()
            + &context(":workspace")
            + &record(
                "response_item",
                serde_json::json!({"id":17,"thread_id":false,"thread_settings":"not metadata","text":"not collected"}),
            )
            + &record(
                "event_msg",
                serde_json::json!({"type":"other_event","id":false}),
            );
        assert_eq!(parse(input.as_bytes(), "mine").unwrap(), Profile::Workspace);
    }
    #[test]
    fn rejects_unknown_inherited_and_malformed_profiles() {
        for v in [
            serde_json::json!({"id":":danger-full-access"}),
            serde_json::json!({"id":":workspace","extends":"custom"}),
            serde_json::json!({"id":":workspace","extra":true}),
            serde_json::json!("bad"),
        ] {
            assert!(Profile::from_native(&v).is_err());
        }
        assert!(parse((header() + "{").as_bytes(), "mine").is_err());
        assert!(parse(header().as_bytes(), "mine").is_err());
    }
}
