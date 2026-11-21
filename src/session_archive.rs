use std::{path::Path, time::Duration};

use serde_json::json;

use crate::{
    config::SourceConfig,
    domain::RuntimeStatus,
    providers::{codex::Rpc, codex_live::LiveClient},
    relocation,
    worktree_discard::SessionTarget,
};

pub(crate) const ACTIVE_TURN: &str = "Wait for the active Codex turn to finish before archiving.";

pub(crate) fn turn_active(status: RuntimeStatus) -> bool {
    matches!(
        status,
        RuntimeStatus::Running | RuntimeStatus::Waiting { .. }
    )
}

pub(crate) async fn archive(state: &Path, target: &SessionTarget) -> Result<(), String> {
    let _lock = crate::folder_move::lock(state)?;
    if crate::worktree_discard::pending(state)?.is_some()
        || crate::folder_move::pending(state)?.is_some()
        || !relocation::pending(state)?.is_empty()
    {
        return Err("Recover the unfinished discard or relocation before archiving.".into());
    }
    tokio::time::timeout(Duration::from_secs(60), archive_in_codex(target))
        .await
        .map_err(|_| "Codex archive timed out before it could be verified.".to_owned())?
}

async fn archive_in_codex(target: &SessionTarget) -> Result<(), String> {
    let SessionTarget { source, session } = target;
    let id = &session.key.native_id;
    let mut rpc = Rpc::start(&source.binary, &source.home)
        .await
        .map_err(|error| error.to_string())?;
    let thread = relocation::read(&mut rpc, id).await?;
    if thread["id"].as_str() != Some(id) || thread["createdAt"].as_i64() != Some(session.created_at)
    {
        return Err("The selected session changed. Refresh and select it again.".into());
    }
    if thread["status"]["type"].as_str() == Some("active") {
        return Err(ACTIVE_TURN.into());
    }
    let config = SourceConfig {
        id: source.id.clone(),
        home: source.home.clone(),
    };
    if let Ok(mut live) = LiveClient::connect(&source.binary, config).await
        && live
            .session_snapshot()
            .await?
            .get(&session.key)
            .is_some_and(|thread| turn_active(thread.status))
    {
        return Err(ACTIVE_TURN.into());
    }

    rpc.call("thread/archive", json!({ "threadId": id }))
        .await
        .map_err(|error| error.to_string())?;
    let (archived_thread, archived) = relocation::listed(&mut rpc, id)
        .await
        .map_err(|error| format!("Codex archive could not be verified. {error}"))?;
    rpc.close().await;
    if !archived || archived_thread["createdAt"].as_i64() != Some(session.created_at) {
        return Err("Codex archive could not be verified.".into());
    }
    Ok(())
}
