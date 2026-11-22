use std::{path::Path, time::Duration};

use serde_json::{Value, json};

use crate::{
    config::SourceConfig,
    domain::{RuntimeStatus, SessionSummary},
    providers::{
        ProviderError, codex::Rpc, codex_live::LiveClient, codex_release, codex_terminals,
    },
    relocation,
    worktree_discard::SessionTarget,
};

const ACTIVE_TURN: &str = "Finish the active turn in Codex, then choose Retry.";

pub(crate) struct Feedback {
    pub message: String,
    pub details: Option<String>,
    pub release: Option<Box<SessionSummary>>,
}

impl Feedback {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            details: None,
            release: None,
        }
    }

    fn failure(message: &str, details: impl ToString) -> Self {
        Self {
            details: Some(details.to_string()),
            ..Self::new(message)
        }
    }
}

enum Failure {
    Writer(ProviderError),
    Blocked(Feedback),
}

impl From<Feedback> for Failure {
    fn from(feedback: Feedback) -> Self {
        Self::Blocked(feedback)
    }
}

fn rpc_failure(error: ProviderError, id: &str) -> Failure {
    if error.is_active_writer(id) {
        return Failure::Writer(error);
    }
    Feedback::failure(
        "Codex could not archive this session. Choose Retry to check again.",
        error,
    )
    .into()
}

fn turn_active(status: RuntimeStatus) -> bool {
    matches!(
        status,
        RuntimeStatus::Running | RuntimeStatus::Waiting { .. }
    )
}

fn coordination(state: &Path) -> Result<crate::folder_move::CoordinationLock, String> {
    let lock = crate::folder_move::lock(state)?;
    if crate::worktree_discard::pending(state)?.is_some()
        || crate::folder_move::pending(state)?.is_some()
        || !relocation::pending(state)?.is_empty()
    {
        return Err("Recover the unfinished discard or relocation before retrying.".into());
    }
    Ok(lock)
}

pub(crate) async fn archive(state: &Path, target: &SessionTarget) -> Result<(), Feedback> {
    let _lock = coordination(state).map_err(Feedback::new)?;
    tokio::time::timeout(Duration::from_secs(60), async {
        match archive_in_codex(target).await {
            Ok(()) => Ok(()),
            Err(Failure::Blocked(feedback)) => Err(feedback),
            Err(Failure::Writer(error)) => {
                let mut feedback = Feedback::failure(
                    "A Codex client still has this session open. Finish its turn or close the session in Codex, then choose Retry.",
                    error,
                );
                // The failed RPC was closed. Use fresh metadata before offering release.
                feedback.release = tokio::time::timeout(Duration::from_secs(12), idle_candidate(target))
                    .await
                    .ok()
                    .flatten()
                    .map(Box::new);
                if feedback.release.is_some() {
                    feedback.message.push_str(" You can also try releasing the idle session here.");
                }
                Err(feedback)
            }
        }
    })
    .await
    .map_err(|_| Feedback::new("Codex archive timed out before it could be verified. Choose Retry to check again."))?
}

fn source_config(target: &SessionTarget) -> SourceConfig {
    SourceConfig {
        id: target.source.id.clone(),
        home: target.source.home.clone(),
    }
}

fn same_session(thread: &Value, session: &SessionSummary) -> bool {
    thread["id"].as_str() == Some(&session.key.native_id)
        && thread["createdAt"].as_i64() == Some(session.created_at)
}

async fn archive_in_codex(target: &SessionTarget) -> Result<(), Failure> {
    let SessionTarget { source, session } = target;
    let id = &session.key.native_id;
    let mut rpc = Rpc::start(&source.binary, &source.home)
        .await
        .map_err(|error| rpc_failure(error, id))?;
    let (listed, archived) = relocation::listed(&mut rpc, id).await.map_err(|error| {
        Feedback::failure(
            "Could not verify the selected session. Choose Retry to check again.",
            error,
        )
    })?;
    if !same_session(&listed, session) {
        return Err(Feedback::new(
            "The selected session changed. Close this dialog and select it again.",
        )
        .into());
    }
    if archived {
        rpc.close().await;
        return Ok(());
    }
    let read = rpc
        .call(
            "thread/read",
            json!({ "threadId": id, "includeTurns": false }),
        )
        .await
        .map_err(|error| rpc_failure(error, id))?;
    let thread = &read["thread"];
    if !same_session(thread, session) {
        return Err(Feedback::new(
            "The selected session changed. Close this dialog and select it again.",
        )
        .into());
    }
    if thread["status"]["type"].as_str() == Some("active") {
        return Err(Feedback::new(ACTIVE_TURN).into());
    }
    if let Ok(mut live) = LiveClient::connect(&source.binary, source_config(target)).await
        && live
            .session_snapshot()
            .await
            .map_err(|error| {
                Feedback::failure(
                    "Could not check the session's live status. Choose Retry to check again.",
                    error,
                )
            })?
            .get(&session.key)
            .is_some_and(|thread| turn_active(thread.status))
    {
        return Err(Feedback::new(ACTIVE_TURN).into());
    }

    rpc.call("thread/archive", json!({ "threadId": id }))
        .await
        .map_err(|error| rpc_failure(error, id))?;
    let (thread, archived) = relocation::listed(&mut rpc, id).await.map_err(|error| {
        Feedback::failure(
            "Codex archive could not be verified. Choose Retry to check again.",
            error,
        )
    })?;
    rpc.close().await;
    if !archived || !same_session(&thread, session) {
        return Err(Feedback::new(
            "Codex archive could not be verified. Choose Retry to check again.",
        )
        .into());
    }
    Ok(())
}

async fn idle_candidate(target: &SessionTarget) -> Option<SessionSummary> {
    let SessionTarget { source, session } = target;
    let mut live = LiveClient::connect(&source.binary, source_config(target))
        .await
        .ok()?;
    let loaded = live.session_snapshot().await.ok()?.remove(&session.key)?;
    let cwd = loaded.cwd?;
    if loaded.status != RuntimeStatus::Idle || session.cwd.as_ref() != Some(&cwd) {
        return None;
    }
    let mut rpc = Rpc::start(&source.binary, &source.home).await.ok()?;
    let (thread, archived) = relocation::listed(&mut rpc, &session.key.native_id)
        .await
        .ok()?;
    let detail = relocation::read(&mut rpc, &session.key.native_id)
        .await
        .ok()?;
    rpc.close().await;
    if !same_session(&thread, session)
        || !same_session(&detail, session)
        || archived
        || thread["cwd"].as_str() != cwd.to_str()
        || detail["cwd"].as_str() != cwd.to_str()
        || !thread["attachedToThreadId"].is_null()
        || !thread["parentThreadId"].is_null()
        || !detail["attachedToThreadId"].is_null()
        || !detail["parentThreadId"].is_null()
        || detail["status"]["type"].as_str() == Some("active")
        || relocation::recorded_profile(&source_config(target), &detail)
            .await
            .ok()?
            == crate::relocation_profile::Profile::Unknown
    {
        return None;
    }
    Some(SessionSummary {
        updated_at: thread["updatedAt"].as_i64()?,
        ..session.clone()
    })
}

pub(crate) async fn release(
    state: &Path,
    target: &SessionTarget,
    reviewed: &SessionSummary,
) -> Feedback {
    let _lock = match coordination(state) {
        Ok(lock) => lock,
        Err(error) => return Feedback::new(error),
    };
    let fresh = tokio::time::timeout(Duration::from_secs(30), idle_candidate(target)).await;
    if !matches!(fresh, Ok(Some(candidate)) if candidate == *reviewed) {
        return Feedback::new(
            "The session changed or is no longer confirmed idle. Check it in Codex, then choose Retry.",
        );
    }
    use codex_release::ReleaseOutcome;
    match codex_release::release_reviewed_idle(
        &target.source.binary,
        &source_config(target),
        reviewed,
    )
    .await
    {
        Ok(ReleaseOutcome::Released | ReleaseOutcome::AlreadyUnloaded) => {
            Feedback::new("The idle session was released. Choose Retry to archive it.")
        }
        Ok(ReleaseOutcome::StillLoaded) => Feedback::new(
            "The session is still loaded. Close the attached Codex client, then choose Retry.",
        ),
        Ok(ReleaseOutcome::Busy) => Feedback::new(ACTIVE_TURN),
        Ok(ReleaseOutcome::SideChat(_) | ReleaseOutcome::Spawned) => {
            Feedback::new("This session depends on another conversation. Close it in Codex.")
        }
        Ok(ReleaseOutcome::Terminals(codex_terminals::Blocker::Commands(_))) => Feedback::new(
            "Background terminals are still running. Close them in Codex, then choose Retry.",
        ),
        Ok(ReleaseOutcome::Terminals(codex_terminals::Blocker::Unavailable(error))) => {
            Feedback::failure(
                "Could not verify background terminals. Check them in Codex, then choose Retry.",
                error,
            )
        }
        Ok(ReleaseOutcome::Unavailable) => Feedback::new(
            "Could not connect to the shared Codex server. Close the session in Codex, then choose Retry.",
        ),
        Err(error) => Feedback::failure(
            "Could not release the idle session. Check it in Codex, then choose Retry.",
            error,
        ),
    }
}
