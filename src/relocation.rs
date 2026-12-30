//! Native single-session relinking. Journals contain metadata, never transcript text.
pub(crate) mod transcript;

use crate::platform::TracrOpenOptions;
use crate::relocation_profile::{Profile, Settings};
use crate::{config::SourceConfig, domain::*, providers::codex::Rpc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
pub use transcript::TranscriptRelink;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Preview {
    pub key: SessionKey,
    pub old: PathBuf,
    pub target: PathBuf,
    pub archived: bool,
    pub created_at: i64,
    pub version: String,
    pub fingerprint: Value,
    #[serde(default)]
    pub profile: Profile,
    #[serde(default)]
    pub unnamed_workspace: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<Box<TranscriptRelink>>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Journal {
    pub format: u32,
    pub preview: Preview,
    pub phase: String,
    pub settings: Option<Value>,
    #[serde(default)]
    pub permission_validation: Option<PermissionValidation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PermissionValidation {
    pub version: u32,
    pub profile: Profile,
}
pub const STILL_LOADED_DETAIL: &str = "Codex still reports this session as loaded. It may still be releasing, or another client may be attached. Close any client using this session, then retry. If already closed, you can retry now.\n\nThe session's folder has not changed.";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum FailureKind {
    PermissionProfile,
    StillLoaded,
    Other,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Failure {
    #[serde(skip)]
    pub terminals: Option<crate::providers::codex_terminals::Blocker>,
    pub kind: FailureKind,
    pub detail: String,
}
impl From<String> for Failure {
    fn from(detail: String) -> Self {
        Self {
            kind: FailureKind::Other,
            terminals: None,
            detail,
        }
    }
}
impl From<&str> for Failure {
    fn from(detail: &str) -> Self {
        detail.to_owned().into()
    }
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.detail.fmt(f)
    }
}
#[derive(Debug)]
pub enum Outcome {
    Verified(Preview),
    Rejected(Failure),
    Unresolved(Failure),
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn destination(input: &str, launch: &Path) -> Result<PathBuf, String> {
    let path = if input == "~" {
        dirs::home_dir().ok_or("Home directory unavailable")?
    } else if let Some(rest) = input.strip_prefix("~/") {
        dirs::home_dir()
            .ok_or("Home directory unavailable")?
            .join(rest)
    } else {
        let p = PathBuf::from(input);
        if p.is_absolute() { p } else { launch.join(p) }
    };
    if input.is_empty() {
        return Err("Choose an existing accessible directory.".into());
    }
    accessible_destination(&path)
}

pub(crate) fn accessible_destination(path: &Path) -> Result<PathBuf, String> {
    if classify_folder(Some(path)) != FolderStatus::Available {
        return Err("Choose an existing accessible directory.".into());
    }
    fs::canonicalize(path).map_err(err)
}
pub(crate) fn journal_path(state: &Path, key: &SessionKey) -> PathBuf {
    hashed_path(
        state,
        &format!("{}\0{}\0{}", key.provider.0, key.source_id.0, key.native_id),
    )
}
fn hashed_path(state: &Path, identity: &str) -> PathBuf {
    // Stable bounded filename; journals themselves retain and verify the full identity.
    let hash = identity
        .as_bytes()
        .iter()
        .fold(0x6c62272e07bb014262b821756295c58du128, |hash, byte| {
            (hash ^ u128::from(*byte)).wrapping_mul(0x0000000001000000000000000000013b)
        });
    state.join("relocations").join(format!("{hash:032x}.json"))
}
pub(crate) fn persist<T: Serialize>(path: &Path, journal: &T) -> Result<(), String> {
    let parent = path.parent().ok_or("Invalid journal path")?;
    fs::create_dir_all(parent).map_err(err)?;
    #[cfg(unix)]
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(err)?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .private()
            .open(&tmp)
            .map_err(err)?;
        file.write_all(&serde_json::to_vec(journal).map_err(err)?)
            .map_err(err)?;
        file.sync_all().map_err(err)?;
        fs::rename(&tmp, path).map_err(err)?;
        crate::platform::sync_directory(parent).map_err(err)
    })();
    let _ = fs::remove_file(tmp);
    result
}
pub fn pending(state: &Path) -> Result<Vec<Journal>, String> {
    let dir = state.join("relocations");
    if !dir.exists() {
        return Ok(vec![]);
    }
    let mut result = vec![];
    for entry in fs::read_dir(dir).map_err(err)? {
        let path = entry.map_err(err)?.path();
        if path.extension().is_some_and(|e| e == "json") {
            let j: Journal = serde_json::from_slice(&fs::read(&path).map_err(err)?).map_err(err)?;
            if j.format != 1 {
                return Err("Unsupported relocation journal format".into());
            }
            if j.phase != "complete" && j.phase != "rejected" {
                result.push(j)
            }
        }
    }
    result.sort_by(|a, b| a.preview.key.cmp(&b.preview.key));
    Ok(result)
}
/// Best-effort diagnostic metadata, never a compatibility gate.
pub(crate) async fn version(binary: &Path) -> String {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::process::Command::new(binary)
            .arg("--version")
            .kill_on_drop(true)
            .output(),
    )
    .await;
    if let Ok(Ok(output)) = output {
        let v = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if output.status.success() && !v.is_empty() {
            return v;
        }
    }
    "unknown".into()
}
pub(crate) async fn listed(rpc: &mut Rpc, id: &str) -> Result<(Value, bool), String> {
    listed_with_parent(rpc, id, None).await
}

pub(crate) async fn listed_with_parent(
    rpc: &mut Rpc,
    id: &str,
    parent: Option<(&str, &str)>,
) -> Result<(Value, bool), String> {
    let mut filters = json!({"sourceKinds": crate::providers::codex::SOURCE_KINDS});
    if let Some((field, parent_id)) = parent {
        filters = json!({(field): parent_id});
    }
    if let Some(found) = find_listed(rpc, id, &filters).await? {
        return Ok(found);
    }
    // Codex can omit spawned threads from the general inventory, even with
    // every source kind selected. Use the native spawn lineage for lookup.
    if parent.is_none() {
        let detail = read(rpc, id).await?;
        let parent = detail["parentThreadId"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| crate::providers::codex::subagent(&detail).and_then(|s| s.parent_id));
        if let Some(parent) = parent {
            filters["parentThreadId"] = json!(parent);
            if let Some(found) = find_listed(rpc, id, &filters).await? {
                return Ok(found);
            }
        }
    }
    Err("Codex did not return this session in its native database listing. Refresh the session list and retry.".into())
}

pub(crate) async fn find_listed(
    rpc: &mut Rpc,
    id: &str,
    filters: &Value,
) -> Result<Option<(Value, bool)>, String> {
    for archived in [false, true] {
        let mut cursor = Value::Null;
        let mut seen = std::collections::BTreeSet::new();
        loop {
            let mut params = filters.clone();
            params["useStateDbOnly"] = json!(true);
            params["limit"] = json!(100);
            params["modelProviders"] = json!([]);
            params["archived"] = json!(archived);
            params["cursor"] = cursor;
            let page = rpc.call("thread/list", params).await.map_err(err)?;
            for thread in page["data"]
                .as_array()
                .ok_or("Invalid directory inventory")?
            {
                if thread["id"].as_str() == Some(id) {
                    return Ok(Some((thread.clone(), archived)));
                }
            }
            cursor = page["nextCursor"].clone();
            if cursor.is_null() {
                break;
            }
            if !seen.insert(cursor.to_string()) {
                return Err("Repeated directory inventory cursor".into());
            }
        }
    }
    Ok(None)
}
pub(crate) async fn listed_for_move(rpc: &mut Rpc, p: &Preview) -> Result<(Value, bool), String> {
    let parent = p.fingerprint["attachedToThreadId"].as_str();
    let (thread, archived) = listed_with_parent(
        rpc,
        &p.key.native_id,
        parent.map(|id| ("attachedToThreadId", id)),
    )
    .await?;
    if thread["attachedToThreadId"].as_str() != parent {
        return Err("Session parent changed during relocation.".into());
    }
    Ok((thread, archived))
}

pub(crate) fn matches_thread(thread: &Value, p: &Preview) -> bool {
    thread["id"].as_str() == Some(&p.key.native_id)
        && thread["createdAt"].as_i64() == Some(p.created_at)
        && thread["attachedToThreadId"] == p.fingerprint["attachedToThreadId"]
}
pub(crate) fn fingerprint(thread: &Value) -> Value {
    let mut fields = serde_json::Map::new();
    for name in [
        "id",
        "createdAt",
        "updatedAt",
        "model",
        "modelProvider",
        "gitInfo",
        "historyMode",
        "projectId",
    ] {
        fields.insert(name.into(), thread[name].clone());
    }
    if let Some(parent) = thread["attachedToThreadId"].as_str() {
        fields.insert("attachedToThreadId".into(), json!(parent));
    }
    Value::Object(fields)
}
pub(crate) fn settings(response: &Value) -> Value {
    let mut fields = serde_json::Map::new();
    for name in [
        "model",
        "modelProvider",
        "approvalPolicy",
        "approvalsReviewer",
        "sandbox",
        "activePermissionProfile",
    ] {
        fields.insert(name.into(), response[name].clone());
    }
    Value::Object(fields)
}
pub(crate) async fn read(rpc: &mut Rpc, id: &str) -> Result<Value, String> {
    let response = rpc
        .call("thread/read", json!({"threadId":id,"includeTurns":false}))
        .await
        .map_err(err)?;
    Ok(response["thread"].clone())
}
pub(crate) async fn recorded_profile(
    source: &SourceConfig,
    thread: &Value,
) -> Result<Profile, String> {
    Profile::from_native(
        &recorded_settings(source, thread)
            .await?
            .active_permission_profile,
    )
}
async fn recorded_settings(source: &SourceConfig, thread: &Value) -> Result<Settings, String> {
    load_settings(source, thread, false).await
}

pub(crate) async fn load_settings(
    source: &SourceConfig,
    thread: &Value,
    family: bool,
) -> Result<Settings, String> {
    let path = thread["path"]
        .as_str()
        .ok_or("Codex did not provide a path for permission metadata verification.")?;
    let path = PathBuf::from(path);
    let home = source.home.clone();
    let id = thread["id"]
        .as_str()
        .ok_or("Missing session identity")?
        .to_owned();
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        tokio::task::spawn_blocking(move || {
            crate::relocation_profile::read_metadata(&home, &path, &id, family)
        }),
    )
    .await
    .map_err(|_| "Timed out reading permission metadata".to_owned())?
    .map_err(err)?
}
fn validate_original(old: &Path) -> Result<(), String> {
    if matches!(
        classify_folder(Some(old)),
        FolderStatus::Available | FolderStatus::Unlinked
    ) {
        Ok(())
    } else {
        Err("The original folder must have a known path and must not be inaccessible.".into())
    }
}
fn validate_distinct(old: &Path, target: &Path) -> Result<(), String> {
    if old == target
        || fs::canonicalize(old)
            .ok()
            .is_some_and(|p| fs::canonicalize(target).ok().as_ref() == Some(&p))
    {
        Err("This session is already in that folder. Choose a different destination.".into())
    } else {
        Ok(())
    }
}
pub async fn preview(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
    target: PathBuf,
) -> Result<Preview, Failure> {
    if session.key.provider.0 != "codex" || session.key.source_id != source.id {
        return Err("Wrong session source".into());
    }
    let old = session.cwd.clone().ok_or("Session has no directory")?;
    validate_original(&old)?;
    validate_distinct(&old, &target)?;
    if classify_folder(Some(&target)) != FolderStatus::Available {
        return Err("Destination is unavailable".into());
    }
    let version = version(binary).await;
    let mut rpc = Rpc::start(binary, &source.home).await.map_err(err)?;
    let result = async {
        let detail = read(&mut rpc, &session.key.native_id).await?;
        let parent = detail["attachedToThreadId"].as_str();
        let (thread, archived) = listed_with_parent(
            &mut rpc,
            &session.key.native_id,
            parent.map(|id| ("attachedToThreadId", id)),
        )
        .await?;
        if thread["attachedToThreadId"].as_str() != parent {
            return Err("Session parent changed during discovery.".into());
        }
        if thread["cwd"].as_str() != old.to_str()
            || detail["cwd"].as_str() != old.to_str()
            || archived != session.archived
        {
            return Err("Session changed; refresh before relinking.".into());
        }
        if !matches!(thread["historyMode"].as_str(), Some("legacy" | "paginated")) {
            return Err("This history format is not verified for relinking.".into());
        }
        if crate::providers::codex::subagent(&detail).is_some() {
            crate::providers::codex_release::check_spawned_relink(binary, source, session).await?;
        }
        if thread["canAcceptDirectInput"] == false || crate::providers::codex::is_guardian(&thread)
        {
            return Err("This session cannot be relocated.".into());
        }
        let saved = recorded_settings(source, &detail).await?;
        let profile = Profile::from_native(&saved.active_permission_profile)?;
        let unnamed_workspace = profile == Profile::Legacy && saved.standard_workspace(&old);
        Ok(Preview {
            key: session.key.clone(),
            old,
            target,
            archived,
            created_at: session.created_at,
            version,
            fingerprint: fingerprint(&thread),
            profile,
            unnamed_workspace,
            transcript: None,
        })
    }
    .await;
    rpc.close().await;
    result
}
pub async fn preview_with_transcript(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    session: &SessionSummary,
    target: PathBuf,
) -> Result<Preview, Failure> {
    let mut plan = preview(binary, source, session, target).await?;
    plan.transcript = transcript::preview(state, &plan.key, &plan.old, &plan.target)
        .await?
        .map(Box::new);
    Ok(plan)
}

pub(crate) fn simple_permissions(
    response: &Value,
    cwd: &Path,
    expected: Profile,
) -> Result<(), Failure> {
    let active =
        Profile::from_native(&response["activePermissionProfile"]).map_err(|detail| Failure {
            kind: FailureKind::PermissionProfile,
            terminals: None,
            detail,
        })?;
    if expected == Profile::Unknown || active != expected {
        return Err(format!(
            "The reviewed permission profile was {}. Codex reported {} on resume. Refresh and review the session again.", expected.label(), active.label()
        ).into());
    }
    verify_sandbox(response, cwd, expected)
}

fn verify_sandbox(response: &Value, cwd: &Path, expected: Profile) -> Result<(), Failure> {
    if expected != Profile::Legacy {
        let sandbox = &response["sandbox"];
        let compatible = match expected {
            Profile::Workspace => {
                sandbox["type"] == "workspaceWrite"
                    && sandbox["networkAccess"] == false
                    && sandbox["excludeTmpdirEnvVar"] == false
                    && sandbox["excludeSlashTmp"] == false
            }
            Profile::ReadOnly => sandbox["type"] == "readOnly" && sandbox["networkAccess"] == false,
            _ => false,
        };
        if !compatible {
            return Err(
                "The built-in permission profile has an unexpected sandbox configuration.".into(),
            );
        }
    }
    let roots = response["runtimeWorkspaceRoots"]
        .as_array()
        .ok_or("Cannot verify workspace roots")?;
    if roots.len() != 1 || roots[0].as_str() != cwd.to_str() {
        return Err("Multi-root workspaces are not yet supported for relinking.".into());
    }
    match response["sandbox"]["type"].as_str() {
        Some("readOnly") => Ok(()),
        Some("workspaceWrite")
            if response["sandbox"]["writableRoots"]
                .as_array()
                .is_some_and(|roots| roots.is_empty()) =>
        {
            Ok(())
        }
        _ => Err(
            "Custom permissions or explicit writable roots are not yet verified for relinking."
                .into(),
        ),
    }
}
pub(crate) async fn resume(rpc: &mut Rpc, id: &str) -> Result<Value, String> {
    resume_with_parent_hint(rpc, id, None, false).await
}

async fn resume_with_parent_hint(
    rpc: &mut Rpc,
    id: &str,
    parent: Option<String>,
    name_workspace: bool,
) -> Result<Value, String> {
    let mut params = json!({"threadId":id,"excludeTurns":true});
    // A bare resume can replace an unnamed workspace with the directory's
    // read-only default. Pin only a freshly verified canonical policy.
    if name_workspace {
        params["permissions"] = json!(":workspace");
    }
    rpc.call("thread/resume", params)
        .await
        .map_err(|error| {
            if error.is_active_writer(id) {
                "Another Codex client has an active writer for this session. Close the session in that client and retry.".into()
            } else if let crate::providers::ProviderError::CodexRpc { packet, .. } = &error
                && packet["code"] == -32600
                && packet["message"].as_str().is_some_and(|m| m.starts_with("cannot resume an unloaded multi-agent v2 sub-agent"))
            {
                let parent = parent.map_or_else(|| "its parent conversation".into(), |id| format!("parent conversation {id}"));
                format!("Codex requires the parent to resume this subagent. Open {parent} to continue working with it.")
            } else {
                err(error)
            }
        })
}

enum WriterPreparation {
    ReleaseIdle,
    Direct,
}

pub async fn execute(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    p: Preview,
    recovery: bool,
) -> Outcome {
    execute_with_progress(binary, source, state, p, recovery, None).await
}
pub async fn execute_with_progress(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    p: Preview,
    recovery: bool,
    progress: Option<tokio::sync::mpsc::UnboundedSender<String>>,
) -> Outcome {
    execute_operation(
        binary,
        source,
        state,
        p,
        recovery,
        progress,
        WriterPreparation::ReleaseIdle,
    )
    .await
}

pub(crate) async fn execute_exclusive(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    p: Preview,
    recovery: bool,
) -> Outcome {
    execute_operation(
        binary,
        source,
        state,
        p,
        recovery,
        None,
        WriterPreparation::Direct,
    )
    .await
}

async fn execute_operation(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    p: Preview,
    recovery: bool,
    progress: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    preparation: WriterPreparation,
) -> Outcome {
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        execute_inner(
            binary,
            source,
            state,
            p.clone(),
            recovery,
            progress,
            preparation,
        ),
    )
    .await
    .unwrap_or_else(|_| Err("Operation timed out; inspect the journal before retrying".into()));
    match result {
        Ok(()) => Outcome::Verified(p),
        Err(e) => {
            if pending(state).map_or(true, |js| js.iter().any(|j| j.preview.key == p.key)) {
                Outcome::Unresolved(e)
            } else {
                Outcome::Rejected(e)
            }
        }
    }
}
async fn execute_inner(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    p: Preview,
    recovery: bool,
    progress: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    preparation: WriterPreparation,
) -> Result<(), Failure> {
    let coordination = crate::folder_move::lock_for_family(state)?;
    crate::family_relink::check_key(state, &p.key)?;
    execute_locked(
        binary,
        source,
        state,
        p,
        recovery,
        progress,
        preparation,
        &coordination,
    )
    .await
}

pub(crate) async fn execute_coordinated(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    p: Preview,
    recovery: bool,
    coordination: &crate::folder_move::CoordinationLock,
) -> Result<(), Failure> {
    execute_locked(
        binary,
        source,
        state,
        p,
        recovery,
        None,
        WriterPreparation::Direct,
        coordination,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_locked(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    mut p: Preview,
    recovery: bool,
    progress: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    preparation: WriterPreparation,
    _coordination: &crate::folder_move::CoordinationLock,
) -> Result<(), Failure> {
    crate::move_session::require_no_pending_live(state, |key| key == &p.key)?;
    crate::family_relink::check_paths(state, &p.old, &p.target)?;
    if p.key.provider.0 != "codex" || p.key.source_id != source.id {
        return Err("Journal source is not configured".into());
    }
    if classify_folder(Some(&p.target)) != FolderStatus::Available {
        return Err("Destination disappeared or became inaccessible".into());
    }
    let mut path = journal_path(state, &p.key);
    if recovery && !path.try_exists().map_err(err)? {
        path = hashed_path(state, &p.key.source_id.0);
    }
    fs::create_dir_all(path.parent().unwrap()).map_err(err)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .private()
        .open(path.with_extension("lock"))
        .map_err(err)?;
    // Advisory lock protects against another tracr process; Codex's native writer lock
    // below protects the actual session across all clients.
    if fs2::FileExt::try_lock_exclusive(&lock).is_err() {
        return Err("Another relocation is running for this source".into());
    }
    if !recovery && pending(state)?.iter().any(|j| j.preview.key == p.key) {
        return Err("Recover the unfinished operation for this session first".into());
    }
    if path.exists() {
        let previous: Journal =
            serde_json::from_slice(&fs::read(&path).map_err(err)?).map_err(err)?;
        if previous.preview.key != p.key {
            return Err("Journal identity collision; refusing to overwrite".into());
        }
    }
    let mut rpc = Rpc::start(binary, &source.home).await.map_err(err)?;
    let mut j = if recovery {
        let saved: Journal = serde_json::from_slice(&fs::read(&path).map_err(err)?).map_err(err)?;
        if saved.preview.key != p.key
            || saved.preview.target != p.target
            || saved.preview.old != p.old
        {
            return Err("Journal changed; inspect it again".into());
        }
        p = saved.preview.clone();
        saved
    } else {
        Journal {
            format: 1,
            preview: p.clone(),
            phase: "prepared".into(),
            settings: None,
            permission_validation: None,
            failure: None,
        }
    };
    let capture = crate::capture::Store::new(state).lock(&p.key)?;
    if !recovery {
        TranscriptRelink::verify_preview(p.transcript.as_deref(), &capture, &p.old, &p.target)
            .await?;
    } else if j.preview.transcript.is_none() && capture.read()?.is_some() {
        return Err(
            "This journal predates transcript capture. Inspect the capture before recovery.".into(),
        );
    }
    if recovery && p.profile == Profile::Unknown {
        if j.settings
            .as_ref()
            .is_some_and(|s| s.get("activePermissionProfile") == Some(&Value::Null))
        {
            p.profile = Profile::Legacy;
            j.preview.profile = Profile::Legacy;
        } else {
            return Err("This older journal has no verified permission profile. Inspect the recorded/native state before attempting another move.".into());
        }
    }
    let mut touched = false;
    let mut changing = false;
    let result: Result<(), Failure> = async {
        let (thread, archived) = listed_for_move(&mut rpc, &p).await?;
        let cwd = thread["cwd"].as_str().ok_or("Missing native directory")?;
        if !matches_thread(&thread, &p)
            || (cwd != p.old.to_string_lossy() && (!recovery || cwd != p.target.to_string_lossy()))
        {
            return Err("Conflict: session identity or directory changed".into());
        }
        if !recovery
            && (fingerprint(&thread) != p.fingerprint
                || archived != p.archived)
        {
            return Err("Preview is stale; review again".into());
        }
        if !recovery {
            validate_original(&p.old)?;
            validate_distinct(&p.old, &p.target)?;
        }
        if recovery && archived && !p.archived {
            return Err("Conflict: session was archived after the operation".into());
        }
        if fs::canonicalize(&p.target).map_err(err)? != p.target {
            return Err("Destination changed since preview".into());
        }
        let detail = read(&mut rpc, &p.key.native_id).await?;
        let saved = recorded_settings(source, &detail).await?;
        let recorded = Profile::from_native(&saved.active_permission_profile)?;
        let can_name_workspace = p.unnamed_workspace && p.profile == Profile::Legacy
            && saved.standard_workspace(&p.old) && j.settings.is_none();
        let resuming_acquisition = recovery && j.phase == "acquiring-writer"
            && can_name_workspace && recorded == Profile::Workspace;
        if (recorded != p.profile && !resuming_acquisition) || p.profile == Profile::Unknown
            || (p.unnamed_workspace && j.settings.is_none() && !can_name_workspace) {
            return Err("Recorded permission profile changed or is unverified; create a fresh relink preview.".into());
        }
        if recovery && p.profile != Profile::Legacy && !j.permission_validation.as_ref().is_some_and(|v| v.version == 1 && v.profile == p.profile) {
            return Err("This journal lacks built-in permission verification. If no move occurred, start a fresh preview; otherwise this operation needs manual recovery review.".into());
        }
        if matches!(preparation, WriterPreparation::ReleaseIdle) {
            if let Some(tx) = &progress { let _ = tx.send("Releasing idle session…".into()); }
            crate::providers::codex_release::prepare(binary, source, &p, recovery).await?;
        }
        if let Some(tx) = &progress { let _ = tx.send("Acquiring exclusive ownership…".into()); }
        persist(&path, &j)?;
        touched = true;
        if archived {
            rpc.call("thread/unarchive", json!({"threadId":p.key.native_id}))
                .await
                .map_err(err)?;
        }
        j.phase = "acquiring-writer".into();
        persist(&path, &j)?;
        // No cwd override here: competing writers are rejected BEFORE any directory mutation.
        let parent = crate::providers::codex::subagent(&detail).and_then(|agent| agent.parent_id);
        let before = resume_with_parent_hint(&mut rpc, &p.key.native_id, parent, can_name_workspace).await?;
        if !matches_thread(&before["thread"], &p) {
            return Err("Writer acquisition returned a different session identity".into());
        }
        let current = before["cwd"].as_str().ok_or("No resolved directory")?;
        if current != p.old.to_string_lossy()
            && (!recovery || current != p.target.to_string_lossy())
        {
            return Err("Conflict: current directory changed".into());
        }
        if can_name_workspace {
            verify_sandbox(&before, Path::new(current), Profile::Workspace)?;
            if Profile::from_native(&before["activePermissionProfile"])? == Profile::Workspace {
                // Resume may persist a name for an existing unnamed policy. Check
                // the full saved rules again while we own the writer.
                let after = recorded_settings(source, &before["thread"]).await?;
                if Profile::from_native(&after.active_permission_profile)? != Profile::Workspace
                    || !after.standard_workspace(&p.old) {
                    return Err("Codex reported Workspace on resume, but its saved permissions do not match the reviewed workspace rules.".into());
                }
                p.profile = Profile::Workspace;
                p.unnamed_workspace = false;
                j.preview = p.clone();
            } else if recorded == Profile::Workspace {
                return Err("The saved Workspace profile was lost on resume. Refresh and review the session again.".into());
            }
        }
        simple_permissions(&before, Path::new(current), p.profile)?;
        if let Some(expected) = &j.settings {
            if expected != &settings(&before) {
                return Err(
                    "Conflict: permissions or model settings changed since the operation began"
                        .into(),
                );
            }
        } else {
            j.settings = Some(settings(&before));
            j.permission_validation = Some(PermissionValidation { version: 1, profile: p.profile });
            persist(&path, &j)?;
        }
        capture.invalidate()?;
        changing = true;
        j.phase = "changing-directory".into();
        persist(&path, &j)?;
        if current != p.target.to_string_lossy() {
            rpc.call(
                "thread/settings/update",
                json!({"threadId":p.key.native_id,"cwd":p.target}),
            )
            .await
            .map_err(err)?;
        }
        // Settings acknowledgement precedes application; poll the loaded settings barrier.
        let mut applied = false;
        for _ in 0..40 {
            let after = resume(&mut rpc, &p.key.native_id).await?;
            if after["cwd"].as_str() == p.target.to_str() {
                simple_permissions(&after, &p.target, p.profile)?;
                if settings(&before) != settings(&after) {
                    return Err("Permission or model settings changed during relinking; inspect recovery.".into());
                }
                applied = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        if !applied {
            return Err("Directory update did not settle".into());
        }
        j.phase = "verifying".into();
        persist(&path, &j)?;
        rpc.close().await;
        rpc = Rpc::start(binary, &source.home).await.map_err(err)?;
        let (listed, _) = listed_for_move(&mut rpc, &p).await?;
        let detail = read(&mut rpc, &p.key.native_id).await?;
        let resumed = resume(&mut rpc, &p.key.native_id).await?;
        if !matches_thread(&listed, &p)
            || listed["cwd"].as_str() != p.target.to_str()
            || detail["cwd"].as_str() != p.target.to_str()
            || resumed["cwd"].as_str() != p.target.to_str()
        {
            return Err("Native verification disagrees on destination".into());
        }
        simple_permissions(&resumed, &p.target, p.profile)?;
        if j.settings.as_ref() != Some(&settings(&resumed)) {
            return Err(
                "Settings changed after restart; inspect permissions and trust before recovery"
                    .into(),
            );
        }
        Ok(())
    }
    .await;
    rpc.close().await;
    // Restore archive state on success and failure without taking over another writer.
    if p.archived && touched {
        let mut restore = Rpc::start(binary, &source.home).await.map_err(err)?;
        // Never archive a session owned by a competing process.
        match resume(&mut restore, &p.key.native_id).await {
            Ok(current)
                if matches_thread(&current["thread"], &p)
                    && (current["cwd"].as_str() == p.old.to_str()
                        || current["cwd"].as_str() == p.target.to_str()) => {}
            Ok(_) => {
                restore.close().await;
                return Err(
                    "Conflict: refusing to archive a session changed by another client".into(),
                );
            }
            Err(error) => {
                restore.close().await;
                return Err(error.into());
            }
        }
        let restored = restore
            .call("thread/archive", json!({"threadId":p.key.native_id}))
            .await
            .map_err(err);
        restored?;
        let restored_state = listed_for_move(&mut restore, &p).await;
        restore.close().await;
        if !restored_state?.1 {
            return Err("Archive restoration was not verified".into());
        }
    }
    if let Err(failure) = &result {
        if touched {
            j.failure = Some(failure.clone());
            if !changing && !recovery {
                j.phase = "rejected".into();
            }
            persist(&path, &j)?;
        }
    }
    result?;
    if let Some(transcript) = &j.preview.transcript {
        j.phase = "relocating-transcript".into();
        persist(&path, &j)?;
        if let Err(failure) = transcript.apply(&capture, &p.target).await {
            j.failure = Some(failure.clone().into());
            persist(&path, &j)?;
            return Err(failure.into());
        }
    }
    j.phase = "complete".into();
    j.failure = None;
    persist(&path, &j)?;
    Ok(())
}

#[cfg(test)]
mod permission_tests {
    use super::*;
    #[test]
    fn builtin_permissions_require_matching_single_root_and_canonical_sandbox() {
        let valid = json!({"activePermissionProfile":{"id":":workspace","extends":null},"runtimeWorkspaceRoots":["/old"],"sandbox":{"type":"workspaceWrite","writableRoots":[],"networkAccess":false,"excludeTmpdirEnvVar":false,"excludeSlashTmp":false}});
        assert!(simple_permissions(&valid, Path::new("/old"), Profile::Workspace).is_ok());
        for (key, value) in [
            ("networkAccess", json!(true)),
            ("writableRoots", json!(["/extra"])),
            ("excludeSlashTmp", json!(true)),
        ] {
            let mut changed = valid.clone();
            changed["sandbox"][key] = value;
            assert!(simple_permissions(&changed, Path::new("/old"), Profile::Workspace).is_err());
        }
        let mut changed = valid.clone();
        changed["runtimeWorkspaceRoots"] = json!(["/old", "/extra"]);
        assert!(simple_permissions(&changed, Path::new("/old"), Profile::Workspace).is_err());
        assert!(simple_permissions(&valid, Path::new("/new"), Profile::Workspace).is_err());
        assert!(simple_permissions(&valid, Path::new("/old"), Profile::Unknown).is_err());
    }
}
