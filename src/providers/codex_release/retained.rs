//! Targeted fallback for a saved idle thread retained after release.
use super::*;
use crate::providers::{
    codex,
    codex_standalone::{Process, exact_writer},
};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Review {
    pub session: SessionSummary,
    writer: Process,
    runtime: String,
    profile: crate::relocation_profile::Profile,
    path: String,
    updated: Value,
    parent: Value,
    attached: Value,
}

async fn inspect(
    client: &mut OperationalClient,
    source: &SourceConfig,
    session: &SessionSummary,
    writer: &Process,
) -> Result<Review, String> {
    let id = &session.key.native_id;
    if session.archived || !loaded(client, id).await? {
        return Err("Session is no longer loaded or is archived.".into());
    }
    let thread = live_thread(client, id).await?;
    verify_identity(&thread, session)?;
    let profile = release_profile(source, &thread).await?;
    let path = thread["path"].as_str().ok_or("Missing saved history.")?;
    if codex::is_guardian(&thread)
        || !Path::new(path).starts_with(source.home.join("sessions"))
        || RuntimeStatus::from_codex(thread.get("status")) != RuntimeStatus::Idle
        || !codex_terminals::list(client, id).await?.is_empty()
        || thread["updatedAt"].as_i64().is_none()
        || thread["parentThreadId"].as_str()
            != session.parent_key().as_ref().map(|p| p.native_id.as_str())
        || thread["attachedToThreadId"].as_str() != session.attached_to_thread_id.as_deref()
        || codex::daemon_pid(&source.home) != Some(writer.pid)
        || exact_writer(&source.home, id)?.as_ref() != Some(writer)
    {
        return Err("Cannot verify an idle session with the original daemon writer.".into());
    }
    Ok(Review {
        session: session.clone(),
        writer: writer.clone(),
        runtime: thread["sessionId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Missing runtime identity.")?
            .into(),
        profile,
        path: path.into(),
        updated: thread["updatedAt"].clone(),
        parent: thread["parentThreadId"].clone(),
        attached: thread["attachedToThreadId"].clone(),
    })
}

pub(crate) async fn review(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
    writer: &Process,
) -> Result<Review, String> {
    let mut client = checked_client(binary, source, session).await?;
    inspect(&mut client, source, session, writer).await
}

pub(crate) async fn close(
    state: &Path,
    binary: &Path,
    source: &SourceConfig,
    approved: &Review,
    valid: impl Fn() -> bool,
) -> Result<(), String> {
    let session = &approved.session;
    let id = &session.key.native_id;
    let mut client = checked_client(binary, source, session).await?;
    let fresh = inspect(&mut client, source, session, &approved.writer).await?;
    if fresh != *approved || !valid() {
        return Err("Session, work or terminal changed. Review Stop again.".into());
    }
    let journal = journal(state);
    if journal.try_exists().map_err(err)? {
        return Err(
            "An interrupted Stop needs recovery. Reopen Tracr before using this fallback.".into(),
        );
    }
    r::persist(&journal, approved)?;
    let last = live_thread(&mut client, id).await?;
    if last["sessionId"] != approved.runtime
        || last["updatedAt"] != approved.updated
        || RuntimeStatus::from_codex(last.get("status")) != RuntimeStatus::Idle
        || !codex_terminals::list(&mut client, id).await?.is_empty()
        || exact_writer(&source.home, id)?.as_ref() != Some(&approved.writer)
        || !valid()
    {
        clear(state)?;
        return Err("Session changed during Stop. Review it again.".into());
    }
    let restored = client.archive_and_restore(id).await.map_err(|e|
        format!("Could not verify restoration of {id}. Check archived sessions in Codex and unarchive it if necessary. {e}"))?;
    verify_restored(source, approved, &restored["thread"]).await?;
    clear(state)
}

async fn verify_restored(
    source: &SourceConfig,
    approved: &Review,
    thread: &Value,
) -> Result<(), String> {
    verify_identity(thread, &approved.session)?;
    if thread["path"] != approved.path
        || thread["parentThreadId"] != approved.parent
        || thread["attachedToThreadId"] != approved.attached
        || release_profile(source, thread).await? != approved.profile
    {
        return Err("Could not verify the restored session location, parent or permissions. Check session history.".into());
    }
    Ok(())
}

fn journal(state: &Path) -> PathBuf {
    state.join("stop-recovery").join("pending.json")
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn clear(state: &Path) -> Result<(), String> {
    let file = journal(state);
    fs::remove_file(&file).map_err(err)?;
    crate::platform::sync_directory(file.parent().unwrap()).map_err(err)
}

pub(crate) fn pending(state: &Path) -> Result<Option<SessionSummary>, String> {
    if !journal(state).try_exists().map_err(err)? {
        return Ok(None);
    }
    Ok(Some(record(state)?.session))
}

fn record(state: &Path) -> Result<Review, String> {
    serde_json::from_slice(&fs::read(journal(state)).map_err(err)?).map_err(err)
}

/// An interrupted fallback is restore-only. Never trust a command or a
/// directory from the journal as a Codex source, or replay the archive.
pub(crate) async fn recover(
    state: &Path,
    binary: &Path,
    source: &SourceConfig,
) -> Result<(), String> {
    let _guard = crate::folder_move::lock(state)?;
    if !journal(state).try_exists().map_err(err)? {
        return Ok(());
    }
    let saved = record(state)?;
    let session = &saved.session;
    let id = &session.key.native_id;
    let mut client = checked_client(binary, source, session).await?;
    let mut metadata = Rpc::start(binary, &source.home).await.map_err(err)?;
    let thread = r::read(&mut metadata, id).await?;
    verify_identity(&thread, session)?;
    let path = Path::new(thread["path"].as_str().ok_or("Missing recovery path.")?);
    if path.starts_with(source.home.join("archived_sessions")) {
        if !Path::new(&saved.path).starts_with(source.home.join("sessions"))
            || thread["parentThreadId"] != saved.parent
            || thread["attachedToThreadId"] != saved.attached
            || release_profile(source, &thread).await? != saved.profile
            || loaded(&mut client, id).await?
            || exact_writer(&source.home, id)?.is_some()
        {
            return Err("Cannot safely verify the archived conversation. Inspect archived sessions in Codex.".into());
        }
        client
            .call("thread/unarchive", json!({"threadId":id}))
            .await?;
    }
    let restored = r::read(&mut metadata, id).await?;
    verify_restored(source, &saved, &restored).await?;
    metadata.close().await;
    clear(state)
}
