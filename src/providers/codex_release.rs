//! Bounded release for explicit operations. Never used by passive monitoring.
use super::{codex::Rpc, codex_live::OperationalClient};
use crate::{
    config::SourceConfig,
    domain::{RuntimeStatus, SessionSummary},
    relocation as r,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    time::Duration,
};
use tokio::time::{sleep, timeout};

/// Native release identity; independent of any proposed destination.
struct ReleaseContext {
    key: crate::domain::SessionKey,
    old: std::path::PathBuf,
    recovery_target: Option<std::path::PathBuf>,
    archived: bool,
    created_at: i64,
    fingerprint: Value,
    profile: crate::relocation_profile::Profile,
}
impl ReleaseContext {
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
    release_idle_checked(binary, source, session, false).await
}

pub(crate) async fn release_reviewed_idle(
    binary: &Path,
    source: &SourceConfig,
    session: &crate::domain::SessionSummary,
) -> Result<ReleaseOutcome, String> {
    release_idle_checked(binary, source, session, true).await
}

async fn release_idle_checked(
    binary: &Path,
    source: &SourceConfig,
    session: &crate::domain::SessionSummary,
    reviewed: bool,
) -> Result<ReleaseOutcome, String> {
    timeout(Duration::from_secs(30), async {
        let mut rpc = Rpc::start(binary, &source.home)
            .await
            .map_err(|e| e.to_string())?;
        let old = session.cwd.clone().ok_or("Missing session directory")?;
        let detail = r::read(&mut rpc, &session.key.native_id).await?;
        if reviewed {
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
        if thread["cwd"].as_str() != old.to_str()
            || thread["createdAt"].as_i64() != Some(session.created_at)
            || (reviewed && (archived || thread["updatedAt"].as_i64() != Some(session.updated_at)))
        {
            return Err("Session changed before release".into());
        }
        let context = ReleaseContext {
            key: session.key.clone(),
            old,
            recovery_target: None,
            archived,
            created_at: session.created_at,
            fingerprint: r::fingerprint(&thread),
            profile: r::recorded_profile(source, &detail).await?,
        };
        rpc.close().await;
        release_inner(binary, source, &context, reviewed).await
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
    timeout(
        Duration::from_secs(30),
        release_inner(
            binary,
            source,
            &ReleaseContext {
                key: preview.key.clone(),
                old: preview.old.clone(),
                recovery_target: recovery.then(|| preview.target.clone()),
                archived: preview.archived,
                created_at: preview.created_at,
                fingerprint: preview.fingerprint.clone(),
                profile: preview.profile,
            },
            false,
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
    verify_home: bool,
) -> Result<ReleaseOutcome, String> {
    if p.key.source_id != source.id || p.key.provider.0 != "codex" {
        return Err("Release source does not match the session".into());
    }
    let mut client = match OperationalClient::connect(binary, source.clone()).await {
        Ok(client) => client,
        Err(_) => return Ok(ReleaseOutcome::Unavailable),
    };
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
    if verify_home && let Some(outcome) = dependent(thread)? {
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
    let (before, archived) = r::listed(&mut metadata, id).await?;
    if verify_home && let Some(outcome) = dependent(&before)? {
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
        || r::recorded_profile(source, thread).await? != p.profile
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
    // Codex replaces only a detached idle runtime. An attached or newly active runtime
    // ignores these overrides. Disconnecting this client never disconnects other clients.
    let resumed = client
        .call(
            "thread/resume",
            json!({"threadId":id,"excludeTurns":true,"config":{"thread_unload_delay_secs":0}}),
        )
        .await?;
    // Unsubscribe even if validation fails; dropping the connection also handles cancellation.
    let validation = if !p.matches(&resumed["thread"]) || resumed["cwd"].as_str() != Some(cwd) {
        Err("Session changed during release".to_owned())
    } else {
        r::simple_permissions(&resumed, Path::new(cwd), p.profile).map_err(|e| e.to_string())
    };
    client
        .call("thread/unsubscribe", json!({"threadId":id}))
        .await?;
    validation?;
    let unloaded = timeout(Duration::from_secs(2), async {
        loop {
            if !loaded(&mut client, id).await? {
                return Ok::<(), String>(());
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    match unloaded {
        Ok(result) => result?,
        Err(_) => return Ok(ReleaseOutcome::StillLoaded),
    }
    let (after, after_archived) = r::listed(&mut metadata, id).await?;
    let detail = r::read(&mut metadata, id).await?;
    if after_archived != archived
        || r::fingerprint(&before) != r::fingerprint(&after)
        || after["cwd"] != before["cwd"]
        || r::recorded_profile(source, &detail).await? != p.profile
    {
        return Err("Session metadata changed during release; refresh and review again.".into());
    }
    metadata.close().await;
    Ok(ReleaseOutcome::Released)
}

/// Verify live work before allowing Tracr to close a reviewed Codex terminal.
pub(crate) async fn verify_terminal_close(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
) -> Result<(), String> {
    timeout(Duration::from_secs(20), async {
        let mut client = OperationalClient::connect(binary, source.clone()).await?;
        client.validate_server_home(&source.home)?;
        let id = session.key.native_id.as_str();
        let ids = loaded_ids(&mut client, None).await?;
        if !ids.contains(id) {
            return Err("Codex no longer reports the parent session loaded.".into());
        }
        let mut threads = BTreeMap::new();
        let mut children = BTreeMap::<String, Vec<String>>::new();
        for child in ids {
            let thread = live_thread(&mut client, &child).await?;
            for field in ["attachedToThreadId", "parentThreadId"] {
                if let Some(parent) = parent_id(&thread, field)? {
                    children
                        .entry(parent.to_owned())
                        .or_default()
                        .push(child.clone());
                }
            }
            threads.insert(child, thread);
        }

        let root = &threads[id];
        if root["createdAt"].as_i64() != Some(session.created_at)
            || root["cwd"].as_str() != session.cwd.as_deref().and_then(Path::to_str)
            || dependent(root)?.is_some()
        {
            return Err("The parent session changed. Review it again.".into());
        }

        let mut pending = vec![id];
        let mut checked = HashSet::new();
        while let Some(child) = pending.pop() {
            if !checked.insert(child) {
                continue;
            }
            if let Some(children) = children.get(child) {
                pending.extend(children.iter().map(String::as_str));
            }
            verify_idle_without_commands(&mut client, child, &threads[child], child == id).await?;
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
            || dependent(&current)?.is_some()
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
