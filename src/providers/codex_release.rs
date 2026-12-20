//! Bounded release for explicit operations. Never used by passive monitoring.
use super::{
    codex::{CodexProvider, Rpc},
    codex_live::OperationalClient,
    codex_terminals::{self, Terminal},
};
use crate::{
    config::SourceConfig,
    domain::{RuntimeStatus, SessionKey, SessionSummary},
    relocation as r,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    time::Duration,
};
use tokio::time::{sleep, timeout};

// Forked rollouts may embed a full parent header and older permissions.
// Only settings explicitly attributed to the child establish its profile.
async fn release_profile(
    source: &SourceConfig,
    thread: &Value,
) -> Result<crate::relocation_profile::Profile, String> {
    if !thread["forkedFromId"].is_null()
        && (!thread["parentThreadId"].is_null() || !thread["attachedToThreadId"].is_null())
    {
        let settings = r::load_settings(source, thread, true).await?;
        return crate::relocation_profile::Profile::from_native(
            &settings.active_permission_profile,
        );
    }
    r::recorded_profile(source, thread).await
}

/// Native release identity; independent of any proposed destination.
struct ReleaseContext {
    key: crate::domain::SessionKey,
    old: std::path::PathBuf,
    recovery_target: Option<std::path::PathBuf>,
    parent: Option<(&'static str, String)>,
    archived: bool,
    created_at: i64,
    fingerprint: Value,
    profile: crate::relocation_profile::Profile,
}
impl ReleaseContext {
    fn parent_filter(&self) -> Option<(&'static str, &str)> {
        self.parent
            .as_ref()
            .map(|(field, id)| (*field, id.as_str()))
    }

    fn matches(&self, thread: &Value) -> bool {
        thread["id"].as_str() == Some(&self.key.native_id)
            && thread["createdAt"].as_i64() == Some(self.created_at)
    }
}

/// Explicit move-dialog operation. No destination, journal, or filesystem mutation.
pub(crate) async fn release_idle(
    binary: &Path,
    source: &SourceConfig,
    session: &crate::domain::SessionSummary,
) -> Result<ReleaseOutcome, String> {
    release_idle_checked(binary, source, session, ReleaseReview::Unreviewed).await
}

pub(crate) async fn release_reviewed_idle(
    binary: &Path,
    source: &SourceConfig,
    session: &crate::domain::SessionSummary,
) -> Result<ReleaseOutcome, String> {
    release_idle_checked(binary, source, session, ReleaseReview::Listing).await
}

pub(crate) async fn release_standalone_idle(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
) -> Result<ReleaseOutcome, String> {
    release_session_idle(binary, source, session, false).await
}

pub(crate) async fn release_session_idle(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
    include_agents: bool,
) -> Result<ReleaseOutcome, String> {
    let origin = if include_agents {
        ReleaseReview::SessionStop
    } else {
        ReleaseReview::Listing
    };
    release_reviewed(binary, source, session, origin).await
}

pub(crate) async fn stop_release(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
    phase: StopPhase<'_>,
) -> Result<ReleaseOutcome, String> {
    release_reviewed(binary, source, session, ReleaseReview::Stop(phase)).await
}

async fn release_reviewed(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
    origin: ReleaseReview<'_>,
) -> Result<ReleaseOutcome, String> {
    if session.archived {
        return Err("Codex must unload archived sessions when their client closes. Close the session in Codex.".into());
    }
    let include_agents = origin.is_stop();
    let result = release_idle_checked(binary, source, session, origin).await?;
    let (field, parent) = match result {
        ReleaseOutcome::SideChat(parent) => ("attachedToThreadId", parent),
        ReleaseOutcome::Spawned if include_agents => (
            "parentThreadId",
            session
                .parent_key()
                .ok_or("Unverified agent parent.")?
                .native_id,
        ),
        other => return Ok(other),
    };
    timeout(Duration::from_secs(30), async {
        let id = &session.key.native_id;
        let mut rpc = Rpc::start(binary, &source.home)
            .await
            .map_err(|e| e.to_string())?;
        let detail = r::read(&mut rpc, id).await?;
        verify_identity(&detail, session)?;
        if include_agents && detail["updatedAt"].as_i64() != Some(session.updated_at) {
            return Err("The conversation changed before release.".into());
        }
        if parent_id(&detail, field)? != Some(parent.as_str()) {
            return Err("Conversation parent changed before release.".into());
        }
        let profile = match release_profile(source, &detail).await {
            Ok(profile) if profile != crate::relocation_profile::Profile::Unknown => profile,
            _ if field == "attachedToThreadId" => return Ok(ReleaseOutcome::SideChat(parent)),
            Err(reason) => {
                return Err(format!(
                    "Could not verify permissions for this conversation. {reason}"
                ));
            }
            _ => return Err("Could not verify permissions for this conversation.".into()),
        };
        let (thread, archived) =
            r::listed_with_parent(&mut rpc, id, Some((field, parent.as_str()))).await?;
        verify_identity(&thread, session)?;
        if archived
            || (!include_agents && thread["updatedAt"].as_i64() != Some(session.updated_at))
            || parent_id(&thread, field)? != Some(parent.as_str())
        {
            return Err("Saved conversation changed before release.".into());
        }
        rpc.close().await;
        let context = ReleaseContext {
            key: session.key.clone(),
            old: session.cwd.clone().ok_or("Missing session directory")?,
            recovery_target: None,
            parent: Some((field, parent.clone())),
            archived,
            created_at: session.created_at,
            fingerprint: r::fingerprint(&thread),
            profile,
        };
        match release_inner(binary, source, &context, origin).await? {
            ReleaseOutcome::StillLoaded if !include_agents && field == "attachedToThreadId" => {
                Ok(ReleaseOutcome::SideChat(parent))
            }
            outcome => Ok(outcome),
        }
    })
    .await
    .map_err(|_| "Conversation release check timed out.".to_owned())?
}

pub(crate) async fn refresh_reviewed_session(
    binary: &Path,
    source: &SourceConfig,
    session: &mut SessionSummary,
) -> Result<(), String> {
    timeout(Duration::from_secs(15), async {
        let mut rpc = Rpc::start(binary, &source.home)
            .await
            .map_err(|e| e.to_string())?;
        let thread = r::read(&mut rpc, &session.key.native_id).await?;
        verify_identity(&thread, session)?;
        session.updated_at = thread["updatedAt"]
            .as_i64()
            .ok_or("Missing saved session timestamp.")?;
        rpc.close().await;
        Ok(())
    })
    .await
    .map_err(|_| "Timed out refreshing the interrupted session.".to_owned())?
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopPhase<'a> {
    Preflight,
    Release(Option<&'a super::codex_standalone::Process>, &'a [Terminal]),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReleaseReview<'a> {
    Unreviewed,
    Listing,
    SessionStop,
    Stop(StopPhase<'a>),
}

impl ReleaseReview<'_> {
    fn is_stop(self) -> bool {
        matches!(self, Self::SessionStop | Self::Stop(_))
    }
}

async fn release_idle_checked(
    binary: &Path,
    source: &SourceConfig,
    session: &crate::domain::SessionSummary,
    origin: ReleaseReview<'_>,
) -> Result<ReleaseOutcome, String> {
    timeout(Duration::from_secs(30), async {
        let mut rpc = Rpc::start(binary, &source.home)
            .await
            .map_err(|e| e.to_string())?;
        let old = session.cwd.clone().ok_or("Missing session directory")?;
        let detail = r::read(&mut rpc, &session.key.native_id).await?;
        if origin != ReleaseReview::Unreviewed {
            if detail["id"].as_str() != Some(&session.key.native_id)
                || detail["cwd"].as_str() != old.to_str()
                || detail["createdAt"].as_i64() != Some(session.created_at)
            {
                return Err("Session changed before release".into());
            }
            if let Some(outcome) = dependent(&detail)? {
                return Ok(outcome);
            }
        }
        let (thread, archived) = r::listed(&mut rpc, &session.key.native_id).await?;
        // Codex's indexed listing can have a later update timestamp than thread/read.
        // Compare timestamps within the representation used to build this review.
        let reviewed_timestamp = match origin {
            ReleaseReview::SessionStop | ReleaseReview::Stop(_) => &detail["updatedAt"],
            _ => &thread["updatedAt"],
        };
        if thread["cwd"].as_str() != old.to_str()
            || thread["createdAt"].as_i64() != Some(session.created_at)
            || (origin != ReleaseReview::Unreviewed
                && (archived || reviewed_timestamp.as_i64() != Some(session.updated_at)))
        {
            return Err("Session changed before release".into());
        }
        let context = ReleaseContext {
            key: session.key.clone(),
            old,
            recovery_target: None,
            parent: None,
            archived,
            created_at: session.created_at,
            fingerprint: r::fingerprint(&thread),
            profile: release_profile(source, &detail).await?,
        };
        rpc.close().await;
        release_inner(binary, source, &context, origin).await
    })
    .await
    .map_err(|_| "Idle release check timed out".to_owned())?
}

fn parent_id<'a>(thread: &'a Value, field: &str) -> Result<Option<&'a str>, String> {
    match &thread[field] {
        Value::Null => Ok(None),
        Value::String(id) if !id.is_empty() => Ok(Some(id)),
        _ => Err("Could not verify the conversation's parent.".into()),
    }
}

fn dependent(thread: &Value) -> Result<Option<ReleaseOutcome>, String> {
    if let Some(parent) = parent_id(thread, "attachedToThreadId")? {
        return Ok(Some(ReleaseOutcome::SideChat(parent.to_owned())));
    }
    Ok(parent_id(thread, "parentThreadId")?.map(|_| ReleaseOutcome::Spawned))
}

async fn check_independent_relink(
    client: &mut OperationalClient,
    thread: &Value,
) -> Result<(), String> {
    if thread["canAcceptDirectInput"] != false {
        return Ok(());
    }
    let Some(parent) = super::codex::subagent(thread).and_then(|agent| agent.parent_id) else {
        return Ok(());
    };
    let response = client
        .call(
            "thread/read",
            json!({"threadId":parent,"includeTurns":false}),
        )
        .await;
    let name = response
        .as_ref()
        .ok()
        .map(|value| &value["thread"])
        .filter(|t| t["id"] == parent)
        .and_then(|t| t["name"].as_str())
        .filter(|name| !name.trim().is_empty());
    let label = name.map_or_else(|| parent.clone(), |name| format!("{name} ({parent})"));
    let child_id = shell_words::quote(thread["id"].as_str().ok_or("Missing subagent ID")?);
    Err(format!(
        "Codex manages this subagent through its parent and blocks a direct folder change. Open the parent conversation {label} to continue.\n\nTo fork this child's history into a new conversation, run this command from the destination folder:\n\ncodex fork -C . {child_id}"
    ))
}

pub(crate) async fn check_spawned_relink(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
) -> Result<(), String> {
    let Ok(mut client) = OperationalClient::connect(binary, source.clone()).await else {
        return Ok(());
    };
    client.validate_server_home(&source.home)?;
    if client.is_loaded(&session.key.native_id).await? {
        let live = client
            .call(
                "thread/read",
                json!({"threadId":session.key.native_id,"includeTurns":false}),
            )
            .await?;
        verify_identity(&live["thread"], session)?;
        check_independent_relink(&mut client, &live["thread"]).await?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseOutcome {
    Released,
    AlreadyUnloaded,
    StillLoaded,
    SideChat(String),
    Spawned,
    Busy,
    Terminals(super::codex_terminals::Blocker),
    /// No connection was established; exclusive native writer acquisition is still required.
    Unavailable,
}

pub(crate) async fn prepare(
    binary: &Path,
    source: &SourceConfig,
    preview: &r::Preview,
    recovery: bool,
) -> Result<(), r::Failure> {
    match release(binary, source, preview, recovery).await? {
        ReleaseOutcome::Released
        | ReleaseOutcome::AlreadyUnloaded
        | ReleaseOutcome::Unavailable => Ok(()),
        ReleaseOutcome::StillLoaded => Err(r::Failure {
            kind: r::FailureKind::StillLoaded,
            detail: r::STILL_LOADED_DETAIL.into(),
            terminals: None,
        }),
        ReleaseOutcome::Terminals(blocker) => Err(blocker.failure()),
        ReleaseOutcome::SideChat(_) | ReleaseOutcome::Spawned => {
            Err("This session depends on another conversation.".into())
        }
        ReleaseOutcome::Busy => Err(
            "This session is active or its state cannot be verified. Close it before moving."
                .into(),
        ),
    }
}

pub async fn release(
    binary: &Path,
    source: &SourceConfig,
    preview: &r::Preview,
    recovery: bool,
) -> Result<ReleaseOutcome, String> {
    let side_parent = preview.fingerprint["attachedToThreadId"].as_str();
    timeout(
        Duration::from_secs(30),
        release_inner(
            binary,
            source,
            &ReleaseContext {
                key: preview.key.clone(),
                old: preview.old.clone(),
                recovery_target: recovery.then(|| preview.target.clone()),
                parent: side_parent.map(|parent| ("attachedToThreadId", parent.to_owned())),
                archived: preview.archived,
                created_at: preview.created_at,
                fingerprint: preview.fingerprint.clone(),
                profile: preview.profile,
            },
            if side_parent.is_some() {
                ReleaseReview::Listing
            } else {
                ReleaseReview::Unreviewed
            },
        ),
    )
    .await
    .map_err(|_| {
        "Timed out releasing the idle session; exclusive ownership was not acquired.".to_owned()
    })?
}

async fn loaded(client: &mut OperationalClient, id: &str) -> Result<bool, String> {
    Ok(loaded_ids(client, Some(id)).await?.contains(id))
}

async fn loaded_ids(
    client: &mut OperationalClient,
    stop_after: Option<&str>,
) -> Result<HashSet<String>, String> {
    let mut loaded = HashSet::new();
    let mut cursor = Value::Null;
    let mut seen = HashSet::new();
    loop {
        let page = client
            .call("thread/loaded/list", json!({"limit":100,"cursor":cursor}))
            .await?;
        let ids = page["data"]
            .as_array()
            .ok_or("Invalid loaded session list")?;
        for value in ids {
            let id = value
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or("Invalid loaded session ID")?;
            loaded.insert(id.to_owned());
            if Some(id) == stop_after {
                return Ok(loaded);
            }
        }
        cursor = page["nextCursor"].clone();
        if cursor.is_null() {
            return Ok(loaded);
        }
        if !cursor.as_str().is_some_and(|id| !id.is_empty()) || !seen.insert(cursor.to_string()) {
            return Err("Invalid or repeated loaded session cursor".into());
        }
    }
}

async fn release_inner(
    binary: &Path,
    source: &SourceConfig,
    p: &ReleaseContext,
    review: ReleaseReview<'_>,
) -> Result<ReleaseOutcome, String> {
    if p.key.source_id != source.id || p.key.provider.0 != "codex" {
        return Err("Release source does not match the session".into());
    }
    let mut client = match OperationalClient::connect(binary, source.clone()).await {
        Ok(client) => client,
        Err(_) => return Ok(ReleaseOutcome::Unavailable),
    };
    let verify_home = review != ReleaseReview::Unreviewed;
    let writer = review
        .is_stop()
        .then(|| super::codex_standalone::exact_writer(&source.home, &p.key.native_id))
        .transpose()?;
    if verify_home {
        client.validate_server_home(&source.home)?;
    }
    let id = &p.key.native_id;
    if !loaded(&mut client, id).await? {
        return Ok(ReleaseOutcome::AlreadyUnloaded);
    }
    let live = client
        .call("thread/read", json!({"threadId":id,"includeTurns":false}))
        .await?;
    let thread = &live["thread"];
    if !p.matches(thread) {
        return Err("Release session identity changed".into());
    }
    if !verify_home && p.parent_filter().is_none() {
        check_independent_relink(&mut client, thread).await?;
    }
    if let Some((field, parent)) = p.parent_filter() {
        if parent_id(thread, field)? != Some(parent) {
            return Err("The conversation parent changed before release.".into());
        }
    } else if verify_home && let Some(outcome) = dependent(thread)? {
        return Ok(outcome);
    }
    match RuntimeStatus::from_codex(thread.get("status")) {
        RuntimeStatus::Unloaded => return Ok(ReleaseOutcome::AlreadyUnloaded),
        RuntimeStatus::Idle => (),
        _ => return Ok(ReleaseOutcome::Busy),
    }
    let cwd = thread["cwd"].as_str().ok_or("Missing release directory")?;
    if cwd != p.old.to_string_lossy()
        && !p
            .recovery_target
            .as_ref()
            .is_some_and(|path| cwd == path.to_string_lossy())
    {
        return Err("Session directory changed before release".into());
    }
    let mut metadata = Rpc::start(binary, &source.home)
        .await
        .map_err(|e| e.to_string())?;
    let (before, archived) = r::listed_with_parent(&mut metadata, id, p.parent_filter()).await?;
    if let Some((field, parent)) = p.parent_filter() {
        if parent_id(&before, field)? != Some(parent) {
            return Err("The conversation parent changed before release.".into());
        }
    } else if verify_home && let Some(outcome) = dependent(&before)? {
        return Ok(outcome);
    }
    if archived || p.archived {
        return Err("Automatic release of loaded archived sessions is not yet verified. Close the session and retry once it is unloaded.".into());
    }
    if !p.matches(&before)
        || before["cwd"] != thread["cwd"]
        || (p.recovery_target.is_none() && r::fingerprint(&before) != p.fingerprint)
    {
        return Err("Session changed before release".into());
    }
    if p.profile == crate::relocation_profile::Profile::Unknown
        || release_profile(source, thread).await? != p.profile
    {
        return Err("Permission profile changed before release".into());
    }
    match super::codex_terminals::list(&mut client, id).await {
        Ok(terminals) if terminals.is_empty() => {}
        Ok(terminals) => {
            return Ok(ReleaseOutcome::Terminals(
                super::codex_terminals::Blocker::Commands(terminals),
            ));
        }
        Err(error) => {
            return Ok(ReleaseOutcome::Terminals(
                super::codex_terminals::Blocker::Unavailable(error),
            ));
        }
    }
    if let Some(ref expected) = writer {
        if &super::codex_standalone::exact_writer(&source.home, id)? != expected {
            return Err("Conversation writer changed before release.".into());
        }
        let fresh = live_thread(&mut client, id).await?;
        if !p.matches(&fresh)
            || fresh["cwd"] != thread["cwd"]
            || fresh["updatedAt"] != thread["updatedAt"]
            || fresh["parentThreadId"] != thread["parentThreadId"]
            || fresh["attachedToThreadId"] != thread["attachedToThreadId"]
            || RuntimeStatus::from_codex(fresh.get("status")) != RuntimeStatus::Idle
        {
            return Err("Session or work changed before release.".into());
        }
    }
    match review {
        // This phase shares every guard with release, but cannot subscribe,
        // change runtime settings or consume the one release attempt.
        ReleaseReview::Stop(StopPhase::Preflight) => return Ok(ReleaseOutcome::StillLoaded),
        ReleaseReview::Stop(StopPhase::Release(expected, _))
            if writer.as_ref().map(Option::as_ref) != Some(expected) =>
        {
            return Err("Conversation writer changed since review.".into());
        }
        _ => {}
    }
    let mut params =
        json!({"threadId":id,"excludeTurns":true,"config":{"thread_unload_delay_secs":0}});
    if review.is_stop() && p.profile == crate::relocation_profile::Profile::Legacy {
        // Without an explicit sandbox Codex converts unnamed workspace-write
        // settings into a named profile during the transient resume.
        let settings = r::load_settings(
            source,
            thread,
            p.parent.is_some() && !thread["forkedFromId"].is_null(),
        )
        .await?;
        if settings.standard_workspace(Path::new(cwd)) {
            params["sandbox"] = json!("workspace-write");
        }
    }
    // Codex replaces only a detached idle runtime. An attached or newly active runtime
    // ignores these overrides. Disconnecting this client never disconnects other clients.
    let resumed = client.call("thread/resume", params).await?;
    // Unsubscribe even if validation fails; dropping the connection also handles cancellation.
    let identity_matches = p.matches(&resumed["thread"]) && resumed["cwd"].as_str() == Some(cwd);
    client
        .call("thread/unsubscribe", json!({"threadId":id}))
        .await?;
    if !identity_matches {
        return Err("Session changed during release".into());
    }
    // A transient resume can report different effective permissions. Session Stop
    // rechecks runtime membership and the saved profile to determine the outcome.
    if !review.is_stop() {
        r::simple_permissions(&resumed, Path::new(cwd), p.profile).map_err(|e| e.to_string())?;
    }
    let unloaded = timeout(Duration::from_secs(2), async {
        loop {
            if !loaded(&mut client, id).await? {
                return Ok::<(), String>(());
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let outcome = match unloaded {
        Ok(result) => {
            result?;
            ReleaseOutcome::Released
        }
        Err(_) if review.is_stop() => ReleaseOutcome::StillLoaded,
        Err(_) => return Ok(ReleaseOutcome::StillLoaded),
    };
    let (after, after_archived) =
        r::listed_with_parent(&mut metadata, id, p.parent_filter()).await?;
    let detail = r::read(&mut metadata, id).await?;
    if review.is_stop()
        && (!p.matches(&detail)
            || detail["cwd"] != thread["cwd"]
            || detail["path"] != thread["path"]
            || ["parentThreadId", "attachedToThreadId"]
                .iter()
                .any(|field| detail[field] != thread[field] || after[field] != before[field]))
    {
        return Err("Saved conversation identity or location changed during release.".into());
    }
    // Codex can persist the reviewed command's exit only when unloading.
    // Accept that timestamp advance only after release, never as permission
    // for another action, and require the exact final command identity.
    let mut expected = r::fingerprint(&before);
    if let ReleaseReview::Stop(StopPhase::Release(_, commands)) = review
        && !commands.is_empty()
        && outcome == ReleaseOutcome::Released
        && let (Some(old), Some(new)) = (before["updatedAt"].as_i64(), after["updatedAt"].as_i64())
        && new > old
    {
        let page = metadata
            .call(
                "thread/items/list",
                json!({"threadId":id,"limit":1,"sortDirection":"desc"}),
            )
            .await
            .map_err(|e| e.to_string())?;
        let item = &page["data"][0]["item"];
        if item["type"] == "commandExecution"
            && item["completedAtMs"].is_i64()
            && commands.iter().any(|c| {
                item["id"] == c.item_id && item["processId"] == c.process_id && item["cwd"] == c.cwd
            })
        {
            expected["updatedAt"] = after["updatedAt"].clone();
        }
    }
    if after_archived != archived
        || expected != r::fingerprint(&after)
        || after["cwd"] != before["cwd"]
        || p.parent_filter().is_some_and(|(field, _)| {
            after[field] != before[field] || detail[field] != before[field]
        })
    {
        return Err("Session metadata changed during release; refresh and review again.".into());
    }
    if release_profile(source, &detail).await? != p.profile {
        return Err("Saved permission profile changed during release.".into());
    }
    metadata.close().await;
    Ok(outcome)
}

struct LiveFamily {
    threads: BTreeMap<String, Value>,
    children: BTreeMap<String, Vec<String>>,
}

impl LiveFamily {
    async fn read(client: &mut OperationalClient) -> Result<Self, String> {
        let mut threads = BTreeMap::new();
        let mut children = BTreeMap::<String, Vec<String>>::new();
        for id in loaded_ids(client, None).await? {
            let thread = live_thread(client, &id).await?;
            for field in ["attachedToThreadId", "parentThreadId"] {
                if let Some(parent) = parent_id(&thread, field)? {
                    children
                        .entry(parent.to_owned())
                        .or_default()
                        .push(id.clone());
                }
            }
            threads.insert(id, thread);
        }
        Ok(Self { threads, children })
    }

    fn descendants<'a>(&'a self, root: &'a str) -> HashSet<&'a str> {
        let mut pending = vec![root];
        let mut seen = HashSet::new();
        while let Some(id) = pending.pop() {
            if seen.insert(id)
                && let Some(children) = self.children.get(id)
            {
                pending.extend(children.iter().map(String::as_str));
            }
        }
        seen
    }

    fn managed_ancestor<'a>(
        &'a self,
        selected: &'a SessionKey,
        managed: &HashSet<SessionKey>,
    ) -> Result<Option<&'a str>, String> {
        let mut id = selected.native_id.as_str();
        let mut seen = HashSet::new();
        while seen.insert(id) {
            let Some(thread) = self.threads.get(id) else {
                return Ok(None);
            };
            let mut key = selected.clone();
            key.native_id = id.into();
            if managed.contains(&key) {
                return Ok(Some(id));
            }
            match parent_id(thread, "attachedToThreadId")?.or(parent_id(thread, "parentThreadId")?)
            {
                Some(parent) => id = parent,
                None => return Ok(None),
            }
        }
        Err("Codex reports a cycle in the conversation family.".into())
    }
}

async fn verify_moved_selection(
    binary: &Path,
    source: &SourceConfig,
    row: &mut SessionSummary,
    live: &Value,
) -> Result<(), String> {
    let moved = CodexProvider::summary(source, live.clone(), false).map_err(|e| e.to_string())?;
    if row.archived
        || row.key != moved.key
        || row.created_at != moved.created_at
        || row.parent_key() != moved.parent_key()
        || row.attached_to_thread_id != moved.attached_to_thread_id
        || !moved.cwd.as_ref().is_some_and(|p| p.is_absolute())
        || !live["path"]
            .as_str()
            .is_some_and(|p| Path::new(p).starts_with(source.home.join("sessions")))
    {
        return Err("Session changed before release".into());
    }
    // A separate app-server reads persisted state without the daemon's live overlay.
    let mut rpc = Rpc::start(binary, &source.home)
        .await
        .map_err(|e| e.to_string())?;
    let saved = r::read(&mut rpc, &row.key.native_id).await?;
    rpc.close().await;
    verify_identity(&saved, &moved)?;
    if ["path", "parentThreadId", "attachedToThreadId"]
        .iter()
        .any(|field| saved[field] != live[field])
    {
        return Err("Session changed before release".into());
    }
    *row = moved;
    Ok(())
}

/// Only a newly selected Delete row can predate a completed live move.
/// Folder operations and every subsequent check pin the reviewed directory.
pub(crate) enum StopSelection<'a> {
    Cached(&'a mut SessionSummary),
    Pinned(&'a SessionSummary),
}

/// Read all loaded identities, including agents whose parent is no longer loaded.
pub(crate) async fn stop_inventory(
    binary: &Path,
    source: &SourceConfig,
    selection: StopSelection<'_>,
) -> Result<Vec<(SessionSummary, Option<String>)>, String> {
    timeout(Duration::from_secs(20), async {
        let selected = match &selection {
            StopSelection::Cached(s) => &**s,
            StopSelection::Pinned(s) => *s,
        };
        let mut client = checked_client(binary, source, selected).await?;
        let mut threads = LiveFamily::read(&mut client).await?.threads;
        let selected = match selection {
            StopSelection::Cached(row) => {
                if let Some(live) = threads.get(&row.key.native_id)
                    && live["cwd"].as_str() != row.cwd.as_deref().and_then(Path::to_str)
                {
                    verify_moved_selection(binary, source, row, live).await?;
                }
                &*row
            }
            StopSelection::Pinned(row) => row,
        };
        let local = source.clone();
        let mut locks =
            tokio::task::spawn_blocking(move || super::codex_standalone::locked_ids(&local.home))
                .await
                .map_err(|e| e.to_string())??;
        let mut ancestors = Vec::new();
        let mut sessions = Vec::new();
        let mut seen = HashSet::new();
        let mut metadata = None;
        loop {
            let (id, thread) = if let Some(entry) = threads.pop_first() {
                entry
            } else if let Some((id, required)) = ancestors
                .pop()
                .map(|id| (id, true))
                .or_else(|| locks.pop().map(|id| (id, false)))
            {
                if seen.contains(&id) || id == selected.key.native_id {
                    continue;
                }
                if metadata.is_none() {
                    metadata = Some(
                        Rpc::start(binary, &source.home)
                            .await
                            .map_err(|e| e.to_string())?,
                    );
                }
                let thread = metadata
                    .as_mut()
                    .expect("metadata connection")
                    .read_if_present(&id)
                    .await
                    .map_err(|e| e.to_string())?;
                let Some(thread) = thread else {
                    // A new thread can hold a lock before its first saved turn.
                    // An optional lock scan is not an ancestry lookup. Ignore
                    // exact absence only outside the loaded set. Closing a
                    // client still requires accounting for every group lock.
                    if !required && !loaded(&mut client, &id).await? {
                        continue;
                    }
                    return Err(format!("Could not verify the relationship of thread {id}. Check the owning Codex client."));
                };
                if thread["id"].as_str() != Some(&id) {
                    return Err("Could not verify a child agent’s ancestry.".into());
                }
                (id, thread)
            } else {
                break;
            };
            seen.insert(id.clone());
            if super::codex::is_guardian(&thread) {
                continue;
            }
            if id == selected.key.native_id {
                verify_identity(&thread, selected)?;
            }
            let attached = parent_id(&thread, "attachedToThreadId")?.map(str::to_owned);
            let archived = thread["path"].as_str().is_some_and(|path| {
                Path::new(path).starts_with(source.home.join("archived_sessions"))
            });
            let session =
                CodexProvider::summary(source, thread, archived).map_err(|e| e.to_string())?;
            if let Some(parent) = session.parent_key() {
                ancestors.push(parent.native_id);
            }
            sessions.push((session, attached));
        }
        if let Some(mut rpc) = metadata {
            rpc.close().await;
        }
        Ok(sessions)
    })
    .await
    .map_err(|_| "Timed out verifying loaded conversations.".to_owned())?
}

/// Resolve a writer lock whose conversation is absent from the daemon inventory.
pub(crate) async fn writer_session(
    binary: &Path,
    source: &SourceConfig,
    id: &str,
) -> Result<Option<(SessionSummary, Option<String>)>, String> {
    timeout(Duration::from_secs(15), async {
        let mut rpc = Rpc::start(binary, &source.home)
            .await
            .map_err(|e| e.to_string())?;
        let thread = r::read(&mut rpc, id).await?;
        rpc.close().await;
        if thread["id"].as_str() != Some(id) {
            return Err("Conversation writer identity changed.".into());
        }
        if super::codex::is_guardian(&thread) {
            return Ok(None);
        }
        let parent = parent_id(&thread, "attachedToThreadId")?.map(str::to_owned);
        let archived = thread["path"]
            .as_str()
            .is_some_and(|p| Path::new(p).starts_with(source.home.join("archived_sessions")));
        Ok(Some((
            CodexProvider::summary(source, thread, archived).map_err(|e| e.to_string())?,
            parent,
        )))
    })
    .await
    .map_err(|_| "Timed out verifying conversation writer.".to_owned())?
}

pub(crate) async fn stop_commands_inventory(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
) -> Result<Vec<Terminal>, String> {
    timeout(Duration::from_secs(15), async {
        let mut client = checked_client(binary, source, session).await?;
        let thread = live_thread(&mut client, &session.key.native_id).await?;
        verify_identity(&thread, session)?;
        codex_terminals::list(&mut client, &session.key.native_id).await
    })
    .await
    .map_err(|_| "Timed out checking background commands.".to_owned())?
}

pub(crate) async fn terminal_close_scope(
    binary: &Path,
    source: &SourceConfig,
    selected: &SessionSummary,
    managed: &HashSet<SessionKey>,
) -> Result<Vec<SessionSummary>, String> {
    if !managed.iter().any(|key| key.source_id == source.id) {
        return Ok(Vec::new());
    }
    timeout(Duration::from_secs(20), async {
        let mut client = checked_client(binary, source, selected).await?;
        let family = LiveFamily::read(&mut client).await?;
        let selected_id = selected.key.native_id.as_str();
        let Some(thread) = family.threads.get(selected_id) else {
            return Ok(Vec::new());
        };
        verify_identity(thread, selected)?;
        let Some(root) = family.managed_ancestor(&selected.key, managed)? else {
            return Ok(Vec::new());
        };
        let mut rpc = Rpc::start(binary, &source.home)
            .await
            .map_err(|e| e.to_string())?;
        let mut ids: Vec<_> = family
            .descendants(root)
            .into_iter()
            .filter(|id| *id != root)
            .collect();
        ids.sort_unstable();
        ids.insert(0, root);
        let mut found = Vec::new();
        for id in ids {
            let live = &family.threads[id];
            let (thread, archived) = if live.get("path").is_some_and(Value::is_null) {
                (live.clone(), false)
            } else {
                let saved = r::read(&mut rpc, id).await?;
                let path = saved["path"]
                    .as_str()
                    .ok_or("A related conversation has no verified history location.")?;
                let archived = Path::new(path).starts_with(source.home.join("archived_sessions"));
                (saved, archived)
            };
            let session =
                CodexProvider::summary(source, thread, archived).map_err(|e| e.to_string())?;
            if session.key.native_id != id {
                return Err("Related session identity changed.".into());
            }
            verify_identity(&family.threads[id], &session)?;
            found.push(session);
        }
        rpc.close().await;
        Ok(found)
    })
    .await
    .map_err(|_| "Timed out checking related Codex sessions.".to_owned())?
}

/// Verify live work before allowing Tracr to close a reviewed Codex terminal.
pub(crate) async fn verify_terminal_close(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
    approved: &[SessionSummary],
) -> Result<(), String> {
    timeout(Duration::from_secs(20), async {
        let mut client = checked_client(binary, source, session).await?;
        let id = session.key.native_id.as_str();
        let family = LiveFamily::read(&mut client).await?;
        let root = family
            .threads
            .get(id)
            .ok_or("Codex no longer reports the parent session loaded.")?;
        verify_identity(root, session)?;
        let checked = family.descendants(id);
        for child in &checked {
            let mut key = session.key.clone();
            key.native_id = (*child).into();
            let reviewed = approved
                .iter()
                .find(|session| session.key == key)
                .ok_or_else(|| {
                    let title = super::codex::context_title(&family.threads[*child]).unwrap_or(child);
                    format!("A related conversation appeared: {title}. Review the affected sessions again.")
                })?;
            verify_identity(&family.threads[*child], reviewed)?;
            verify_idle_without_commands(&mut client, child, &family.threads[*child], *child == id)
                .await?;
        }
        // Recheck activity after the background-terminal queries.
        for child in checked.into_iter().filter(|child| *child != id) {
            let thread = live_thread(&mut client, child).await?;
            if !matches!(
                RuntimeStatus::from_codex(thread.get("status")),
                RuntimeStatus::Idle | RuntimeStatus::Unloaded
            ) {
                return Err(
                    "A dependent conversation became active or could not be verified idle.".into(),
                );
            }
        }
        let current = live_thread(&mut client, id).await?;
        if current["createdAt"] != root["createdAt"]
            || current["cwd"] != root["cwd"]
            || current["attachedToThreadId"] != root["attachedToThreadId"]
            || current["parentThreadId"] != root["parentThreadId"]
            || RuntimeStatus::from_codex(current.get("status")) != RuntimeStatus::Idle
        {
            return Err("The parent session changed or is no longer idle.".into());
        }
        Ok(())
    })
    .await
    .map_err(|_| "Timed out checking for active conversations or background commands.".to_owned())?
}

async fn live_thread(client: &mut OperationalClient, id: &str) -> Result<Value, String> {
    let response = client
        .call("thread/read", json!({"threadId":id,"includeTurns":false}))
        .await?;
    let thread = &response["thread"];
    if thread["id"].as_str() != Some(id) {
        return Err("Codex returned a different live session.".into());
    }
    Ok(thread.clone())
}

async fn verify_idle_without_commands(
    client: &mut OperationalClient,
    id: &str,
    thread: &Value,
    parent: bool,
) -> Result<(), String> {
    let label = if parent {
        "The parent session"
    } else {
        "A dependent conversation"
    };
    let status = RuntimeStatus::from_codex(thread.get("status"));
    if !parent && status == RuntimeStatus::Unloaded {
        return Ok(());
    }
    if status != RuntimeStatus::Idle {
        return Err(format!(
            "{label} is active, waiting, or could not be verified idle."
        ));
    }
    let terminals = super::codex_terminals::list(client, id)
        .await
        .map_err(|error| format!("Could not verify background commands for {id}. {error}"))?;
    if !terminals.is_empty() {
        return Err(format!("{label} has background commands running."));
    }
    Ok(())
}

pub(crate) async fn side_chat_loaded(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
    parent: &str,
) -> Result<bool, String> {
    timeout(Duration::from_secs(10), async {
        let mut client = OperationalClient::connect(binary, source.clone()).await?;
        client.validate_server_home(&source.home)?;
        let id = &session.key.native_id;
        if !loaded(&mut client, id).await? {
            return Ok(false);
        }
        let thread = live_thread(&mut client, id).await?;
        if thread["createdAt"].as_i64() != Some(session.created_at)
            || parent_id(&thread, "attachedToThreadId")? != Some(parent)
        {
            return Err("The side chat identity or parent changed.".into());
        }
        Ok(RuntimeStatus::from_codex(thread.get("status")) != RuntimeStatus::Unloaded)
    })
    .await
    .map_err(|_| "Side chat status check timed out.".to_owned())?
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActiveTurn {
    pub id: String,
    pub status: RuntimeStatus,
}

#[derive(Clone)]
pub(crate) enum LiveWork {
    Unloaded,
    Idle(Vec<Terminal>),
    Active(ActiveTurn),
}

async fn checked_client(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
) -> Result<OperationalClient, String> {
    if session.key.source_id != source.id || session.key.provider.0 != "codex" {
        return Err("Release source does not match the session.".into());
    }
    let client = OperationalClient::connect(binary, source.clone()).await?;
    client.validate_server_home(&source.home)?;
    Ok(client)
}

pub(crate) async fn release_inventory(
    binary: &Path,
    source: &SourceConfig,
) -> Result<HashSet<String>, String> {
    timeout(Duration::from_secs(20), async {
        let mut client = OperationalClient::connect(binary, source.clone()).await?;
        client.validate_server_home(&source.home)?;
        loaded_ids(&mut client, None).await
    })
    .await
    .map_err(|_| "Timed out checking which sessions Codex has loaded.".to_owned())?
}

fn verify_identity(thread: &Value, session: &SessionSummary) -> Result<(), String> {
    if thread["id"].as_str() != Some(&session.key.native_id)
        || thread["createdAt"].as_i64() != Some(session.created_at)
        || session.cwd.as_deref().and_then(Path::to_str) != thread["cwd"].as_str()
    {
        return Err("Session changed before release".into());
    }
    Ok(())
}

pub(crate) async fn active_turn(
    client: &mut OperationalClient,
    id: &str,
    status: RuntimeStatus,
) -> Result<ActiveTurn, String> {
    let response = client
        .call(
            "thread/turns/list",
            json!({
                "threadId":id, "limit":1, "sortDirection":"desc", "itemsView":"notLoaded"
            }),
        )
        .await;
    let turns = match response {
        Ok(response) => response["data"].as_array().cloned(),
        Err(error) if error.contains("-32601") || error.contains("-32602") => {
            let response = client
                .call("thread/read", json!({"threadId":id, "includeTurns":true}))
                .await?;
            if response["thread"]["id"].as_str() != Some(id) {
                return Err("Codex returned a different live session.".into());
            }
            response["thread"]["turns"].as_array().cloned()
        }
        Err(error) => return Err(error),
    };
    let mut current = turns
        .iter()
        .flatten()
        .filter(|turn| turn["status"] == "inProgress");
    let id = current
        .next()
        .and_then(|turn| turn["id"].as_str())
        .filter(|id| !id.is_empty());
    match id {
        Some(id) if current.next().is_none() => Ok(ActiveTurn {
            id: id.into(),
            status,
        }),
        _ => Err(
            "Active or live status could not be verified. Codex did not identify one active turn."
                .into(),
        ),
    }
}

pub(crate) async fn inspect_live_work(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
) -> Result<LiveWork, String> {
    timeout(Duration::from_secs(20), async {
        let mut client = checked_client(binary, source, session).await?;
        let id = &session.key.native_id;
        if !loaded(&mut client, id).await? {
            return Ok(LiveWork::Unloaded);
        }
        let thread = live_thread(&mut client, id).await?;
        verify_identity(&thread, session)?;
        match RuntimeStatus::from_codex(thread.get("status")) {
            RuntimeStatus::Unloaded => {
                Err("Codex still lists this session as loaded. Review Stop again.".into())
            }
            RuntimeStatus::Idle => Ok(LiveWork::Idle(
                codex_terminals::list(&mut client, id)
                    .await
                    .map_err(|error| format!("Could not verify background commands. {error}"))?,
            )),
            status @ (RuntimeStatus::Running | RuntimeStatus::Waiting { .. }) => Ok(
                LiveWork::Active(active_turn(&mut client, id, status).await?),
            ),
            _ => Err("Active or live status could not be verified.".into()),
        }
    })
    .await
    .map_err(|_| "Live release check timed out.".to_owned())?
}

pub(crate) async fn interrupt_reviewed(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
    reviewed: &ActiveTurn,
) -> Result<bool, String> {
    timeout(Duration::from_secs(20), async {
        let writer = super::codex_standalone::exact_writer(&source.home, &session.key.native_id)?;
        let mut client = checked_client(binary, source, session).await?;
        let id = &session.key.native_id;
        if !loaded(&mut client, id).await? {
            return Ok(false);
        }
        let thread = live_thread(&mut client, id).await?;
        verify_identity(&thread, session)?;
        let status = RuntimeStatus::from_codex(thread.get("status"));
        match status {
            RuntimeStatus::Idle | RuntimeStatus::Unloaded => return Ok(false),
            RuntimeStatus::Running | RuntimeStatus::Waiting { .. } => {}
            _ => return Err("The turn's status could not be verified.".into()),
        }
        if active_turn(&mut client, id, status).await?.id != reviewed.id {
            return Err("The active turn changed. Review it again.".into());
        }
        if super::codex_standalone::exact_writer(&source.home, id)? != writer {
            return Err("Conversation writer changed before turn interruption.".into());
        }
        client
            .call(
                "turn/interrupt",
                json!({"threadId":id,"turnId":reviewed.id}),
            )
            .await?;
        loop {
            if !loaded(&mut client, id).await? {
                return Ok(true);
            }
            let thread = live_thread(&mut client, id).await?;
            verify_identity(&thread, session)?;
            let status = RuntimeStatus::from_codex(thread.get("status"));
            match status {
                RuntimeStatus::Idle | RuntimeStatus::Unloaded => return Ok(true),
                RuntimeStatus::Running | RuntimeStatus::Waiting { .. }
                    if active_turn(&mut client, id, status).await?.id == reviewed.id => {}
                _ => {
                    return Err(
                        "The turn changed or its interruption could not be verified.".into(),
                    );
                }
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .map_err(|_| "Could not verify that the reviewed turn stopped in time.".to_owned())?
}

pub(crate) async fn stop_reviewed_commands(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
    reviewed: &[Terminal],
) -> Result<(), String> {
    stop_reviewed_commands_with_progress(binary, source, session, reviewed, |_, _| {}).await
}

pub(crate) async fn stop_reviewed_commands_with_progress(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
    reviewed: &[Terminal],
    mut progress: impl FnMut(&Terminal, bool),
) -> Result<(), String> {
    timeout(Duration::from_secs(30), async {
        let writer = super::codex_standalone::exact_writer(&source.home, &session.key.native_id)?;
        let mut client = checked_client(binary, source, session).await?;
        let id = &session.key.native_id;
        for command in reviewed {
            if !loaded(&mut client, id).await? {
                return Ok(());
            }
            let thread = live_thread(&mut client, id).await?;
            verify_identity(&thread, session)?;
            if RuntimeStatus::from_codex(thread.get("status")) != RuntimeStatus::Idle {
                return Err("The session is no longer verified idle.".into());
            }
            if super::codex_standalone::exact_writer(&source.home, id)? != writer {
                return Err("Conversation writer changed before stopping commands.".into());
            }
            progress(command, false);
            codex_terminals::stop_one_reviewed(&mut client, id, command, reviewed)
                .await
                .map_err(|blocker| match blocker {
                    codex_terminals::Blocker::Commands(remaining)
                        if remaining.contains(command) =>
                    {
                        "Could not verify that the command stopped.".to_owned()
                    }
                    codex_terminals::Blocker::Commands(_) => {
                        "The background command list changed. Review it again.".to_owned()
                    }
                    codex_terminals::Blocker::Unavailable(error) => error,
                })?;
            progress(command, true);
        }
        if loaded(&mut client, id).await?
            && !codex_terminals::list(&mut client, id).await?.is_empty()
        {
            return Err("Background commands remain. Review them again.".into());
        }
        Ok(())
    })
    .await
    .map_err(|_| "Stopping commands timed out.".to_owned())?
}

pub(crate) mod daemon_restart;
pub(crate) mod retained;
