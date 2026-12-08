//! Scriptable relocation. Live moves update the owning daemon, never acquire a second writer.
use crate::{
    browser::{Browser, Discovery, SourceSpec},
    config::SourceConfig,
    domain::{SessionKey, SessionSummary},
    providers::{codex::Rpc, codex_live::OperationalClient},
    relocation::{self, Outcome},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Deserialize, Serialize)]
struct LiveJournal {
    schema_version: u32,
    key: SessionKey,
    old: PathBuf,
    destination: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_at: Option<i64>,
    settings: Value,
    phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transcript: Option<relocation::TranscriptRelink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verification_error: Option<String>,
}

fn unfinished_live_moves(state: &Path) -> Result<Vec<(PathBuf, LiveJournal)>, String> {
    let entries = match fs::read_dir(state.join("live-relocations")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.to_string()),
    };
    let mut pending = vec![];
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let journal: LiveJournal =
            serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
                .map_err(|e| format!("Invalid live relocation journal {}: {e}", path.display()))?;
        if journal.phase != "complete" {
            pending.push((path, journal));
        }
    }
    Ok(pending)
}

pub(crate) fn has_pending_live(state: &Path, key: &SessionKey) -> Result<bool, String> {
    Ok(unfinished_live_moves(state)?
        .iter()
        .any(|(_, j)| &j.key == key))
}

pub(crate) fn require_no_pending_live(
    state: &Path,
    includes: impl Fn(&SessionKey) -> bool,
) -> Result<(), String> {
    if let Some((path, _)) = unfinished_live_moves(state)?
        .into_iter()
        .find(|(_, journal)| includes(&journal.key))
    {
        return Err(format!(
            "An unfinished live move needs verification. Retry the original tracr move-session command. Journal: {}",
            path.display()
        ));
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub schema_version: u32,
    pub status: String,
    pub session: Option<SessionSummary>,
    pub destination: PathBuf,
    pub journal: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript_change: Option<String>,
    pub error: Option<String>,
    #[serde(skip)]
    review: Option<LiveReview>,
}
impl Report {
    pub fn failure(destination: PathBuf, error: String) -> Self {
        Self {
            schema_version: 1,
            status: "rejected".into(),
            session: None,
            destination,
            journal: None,
            transcript_change: None,
            error: Some(error),
            review: None,
        }
    }
    pub fn success(&self) -> bool {
        self.error.is_none()
    }
}

pub struct Request {
    pub id: String,
    pub target: PathBuf,
    pub from: Option<PathBuf>,
    pub live: bool,
    pub dry_run: bool,
}

pub async fn run(
    binary: &Path,
    sources: Vec<SourceConfig>,
    state: &Path,
    request: Request,
) -> Report {
    let mut report = Report::failure(request.target.clone(), String::new());
    let result = tokio::time::timeout(
        Duration::from_secs(150),
        perform(binary, sources, state, &request, &mut report),
    )
    .await;
    match result {
        Ok(Ok(())) => report.error = None,
        Ok(Err(error)) => report.error = Some(error),
        Err(_) => report.error = Some("Move timed out. Inspect the reported journal and native session directory before retrying.".into()),
    }
    report
}

async fn select(
    binary: &Path,
    sources: &[SourceConfig],
    id: &str,
) -> Result<SessionSummary, String> {
    let mut browser = Browser::new(
        sources
            .iter()
            .map(|source| SourceSpec::Codex {
                binary: binary.to_owned(),
                source: source.clone(),
            })
            .collect(),
    );
    browser.include_archived = true;
    let mut discovery = Discovery::new();
    discovery.refresh(&mut browser);
    while browser.loading() {
        let update = discovery
            .rx
            .recv()
            .await
            .ok_or("Session discovery stopped")?;
        browser.apply(update);
    }
    let diagnostics = browser.diagnostics();
    let sessions: Vec<_> = browser
        .all()
        .into_iter()
        .filter(|s| s.key.native_id == id)
        .collect();
    discovery.close(&mut browser).await;
    if diagnostics.iter().any(|s| !s.complete) {
        return Err("Incomplete session inventory; cannot select a unique session. Check tracr list --json or explicitly select --codex-home.".into());
    }
    match sessions.as_slice() {
        [session] => Ok(session.clone()),
        [] => Err("Session not found in the configured Codex sources.".into()),
        _ => Err("Session ID is ambiguous across sources; select --codex-home explicitly.".into()),
    }
}

async fn perform(
    binary: &Path,
    sources: Vec<SourceConfig>,
    state: &Path,
    request: &Request,
    report: &mut Report,
) -> Result<(), String> {
    let target = std::fs::canonicalize(&request.target).map_err(|e| format!("Destination: {e}"))?;
    if !target.is_dir() {
        return Err("Destination must be an existing directory.".into());
    }
    // RPC paths are JSON strings: never silently replace non-UTF-8 bytes.
    target.to_str().ok_or("Destination is not UTF-8")?;
    report.destination = target.clone();
    let session = select(binary, &sources, &request.id).await?;
    report.session = Some(session.clone());
    let source = sources
        .iter()
        .find(|s| s.id == session.key.source_id)
        .ok_or("Session source disappeared")?;
    let old = session.cwd.as_deref().ok_or("Session has no directory")?;
    let coordination = crate::folder_move::lock(state)?;
    let mut pending = unfinished_live_moves(state)?
        .into_iter()
        .filter(|(_, journal)| journal.key == session.key);
    if let Some((path, mut journal)) = pending.next() {
        report.journal = Some(path.clone());
        report.status = "unresolved".into();
        if pending.next().is_some() {
            return Err("Multiple unfinished live moves for this session. Inspect the live relocation journals.".into());
        }
        if journal.schema_version != 1 || journal.phase != "updating" {
            return Err("Unsupported unfinished live relocation journal.".into());
        }
        if journal.destination != target
            || request
                .from
                .as_ref()
                .is_some_and(|from| !same_path(from, &journal.old))
            || journal
                .created_at
                .is_some_and(|created| created != session.created_at)
        {
            return Err(
                "Retry the original live move with the journal's source and destination.".into(),
            );
        }
        if let Some(error) = journal.verification_error {
            return Err(error);
        }
        if !saved_at_destination(binary, source, &session, &target, false).await? {
            return Err("The attempted live update has not been verified at the destination. Inspect the journal and saved session before cleanup.".into());
        }
        report.transcript_change = journal.transcript.as_ref().map(|plan| plan.description());
        if !request.dry_run {
            if let Some(transcript) = &journal.transcript {
                let lock = crate::capture::Store::new(state).lock(&session.key)?;
                transcript.apply(&lock, &target).await?;
            }
            journal.phase = "complete".into();
            relocation::persist(&path, &journal)?;
        }
        report.status = "already_at_destination".into();
        return Ok(());
    }
    if let Some(from) = &request.from {
        // Repeated invocations may verify an already-applied move.
        if !same_path(from, old) && old != target {
            return Err("Session is no longer in --from; refusing to move it.".into());
        }
    }
    if !request.live
        && let Some(journal) = relocation::pending(state)?
            .into_iter()
            .find(|journal| journal.preview.key == session.key)
    {
        let preview = journal.preview;
        if preview.target != target
            || request
                .from
                .as_ref()
                .is_some_and(|from| !same_path(from, &preview.old))
        {
            return Err(
                "Retry the original move with the journal's source and destination.".into(),
            );
        }
        drop(coordination);
        return finish_exclusive(binary, source, state, request, report, preview, true).await;
    }
    if !request.live && old == target {
        if !saved_at_destination(binary, source, &session, &target, session.archived).await? {
            return Err("Native session readback disagrees on the destination.".into());
        }
        report.status = "already_at_destination".into();
        return Ok(());
    }
    if request.live && session.archived {
        return Err("Archived sessions cannot be moved live.".into());
    }
    let owner = async {
        let mut client = OperationalClient::connect(binary, source.clone()).await?;
        Ok::<_, String>(client.is_loaded(&request.id).await?.then_some(client))
    }
    .await;
    match owner {
        Ok(Some(mut client)) => {
            return live(
                binary,
                source,
                state,
                request,
                report,
                &session,
                &mut client,
                None,
            )
            .await;
        }
        Ok(None) if request.live => {
            return Err(
                "Live relocation requires a session already loaded by the shared Codex daemon."
                    .into(),
            );
        }
        Err(error) if request.live => {
            return Err(format!(
                "Cannot verify ownership through the shared Codex daemon: {error}"
            ));
        }
        _ => {}
    }
    // The exclusive path takes the same lock and checks for unresolved live updates again.
    drop(coordination);
    let preview = relocation::preview_with_transcript(binary, source, state, &session, target)
        .await
        .map_err(|e| e.to_string())?;
    finish_exclusive(binary, source, state, request, report, preview, false).await
}

async fn finish_exclusive(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    request: &Request,
    report: &mut Report,
    preview: relocation::Preview,
    recovery: bool,
) -> Result<(), String> {
    report.transcript_change = preview.transcript.as_ref().map(|plan| plan.description());
    if request.dry_run {
        report.status = "preview".into();
        return Ok(());
    }
    report.status = "unresolved".into();
    report.journal = Some(relocation::journal_path(state, &preview.key));
    match relocation::execute_exclusive(binary, source, state, preview, recovery).await {
        Outcome::Verified(_) => {
            report.status = "moved".into();
            Ok(())
        }
        Outcome::Rejected(e) => {
            report.status = "rejected".into();
            report.journal = None;
            Err(e.to_string())
        }
        Outcome::Unresolved(e) => Err(e.to_string()),
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || fs::canonicalize(a)
            .ok()
            .zip(fs::canonicalize(b).ok())
            .is_some_and(|(a, b)| a == b)
}

fn at_destination(thread: &Value, session: &SessionSummary, target: &Path) -> bool {
    thread["id"].as_str() == Some(&session.key.native_id)
        && thread["createdAt"].as_i64() == Some(session.created_at)
        && thread["cwd"].as_str() == target.to_str()
}

pub(crate) async fn saved_at_destination(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
    target: &Path,
    expected_archived: bool,
) -> Result<bool, String> {
    let mut rpc = Rpc::start(binary, &source.home)
        .await
        .map_err(|e| e.to_string())?;
    let result = async {
        let (listed, archived) = relocation::listed(&mut rpc, &session.key.native_id).await?;
        let detail = relocation::read(&mut rpc, &session.key.native_id).await?;
        Ok(archived == expected_archived
            && at_destination(&listed, session, target)
            && at_destination(&detail, session, target))
    }
    .await;
    rpc.close().await;
    result
}

async fn settings(client: &mut OperationalClient, id: &str) -> Result<Value, String> {
    client
        .call(
            "thread/resume",
            json!({"threadId": id, "excludeTurns": true}),
        )
        .await
}

fn invariant_settings(value: &Value) -> Value {
    let mut result = relocation::settings(value);
    for field in [
        "serviceTier",
        "reasoningEffort",
        "collaborationMode",
        "multiAgentMode",
        "disabledPluginIds",
    ] {
        result[field] = value[field].clone();
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn live(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    request: &Request,
    report: &mut Report,
    session: &SessionSummary,
    client: &mut OperationalClient,
    reviewed: Option<(&LiveReview, Option<&Path>)>,
) -> Result<(), String> {
    if session.archived {
        return Err("Archived sessions cannot be moved live.".into());
    }
    if crate::folder_move::pending(state)?.is_some() || !relocation::pending(state)?.is_empty() {
        return Err("Recover unfinished folder/session relocations before moving live.".into());
    }
    let target = report.destination.as_path();
    client.validate_server_home(&source.home)?;
    // Override-free resume attaches to the existing runtime; it starts no model turn.
    let before = settings(client, &request.id).await?;
    let old = session.cwd.as_deref().ok_or("Session has no directory")?;
    if before["thread"]["id"] != request.id
        || before["cwd"].as_str() != old.to_str()
        || before["thread"]["createdAt"].as_i64() != Some(session.created_at)
    {
        return Err("Session identity or directory changed during discovery.".into());
    }
    if !matches!(
        before["thread"]["historyMode"].as_str(),
        Some("legacy" | "paginated")
    ) || before["thread"]["canAcceptDirectInput"] == false
        || crate::providers::codex::is_guardian(&before["thread"])
    {
        return Err("Unsupported live session history or input mode.".into());
    }
    let environments = before["thread"]["environments"]
        .as_array()
        .ok_or("Cannot verify live environments")?;
    if environments.len() != 1
        || environments[0]["environmentId"] != "local"
        || environments[0]["cwd"].as_str() != old.to_str()
    {
        return Err("Live relocation supports a single local environment only.".into());
    }
    let profile = relocation::recorded_profile(source, &before["thread"]).await?;
    relocation::simple_permissions(&before, old, profile).map_err(|e| e.to_string())?;
    if old == target {
        report.status = "already_at_destination".into();
        return Ok(());
    }
    let transcript = relocation::transcript::preview(state, &session.key, old, target).await?;
    let review = LiveReview {
        settings: invariant_settings(&before),
        transcript: transcript.clone(),
        profile,
    };
    if reviewed.is_some_and(|(expected, _)| expected != &review) {
        return Err(
            "Live settings, permission profile or transcript changed. Review the move again."
                .into(),
        );
    }
    report.review = Some(review);
    report.transcript_change = transcript.as_ref().map(|plan| plan.description());
    if request.dry_run {
        report.status = "preview".into();
        return Ok(());
    }
    if std::fs::canonicalize(target).map_err(|e| e.to_string())? != target {
        return Err("Destination changed during validation.".into());
    }
    let capture = crate::capture::Store::new(state).lock(&session.key)?;
    relocation::TranscriptRelink::verify_preview(transcript.as_ref(), &capture, old, target)
        .await?;
    let path = if let Some((_, Some(path))) = reviewed {
        path.to_owned()
    } else {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        state
            .join("live-relocations")
            .join(format!("{stamp}-{}.json", std::process::id()))
    };
    let mut journal = LiveJournal {
        schema_version: 1,
        key: session.key.clone(),
        old: old.to_owned(),
        destination: target.to_owned(),
        created_at: Some(session.created_at),
        settings: invariant_settings(&before),
        phase: "updating".into(),
        transcript,
        verification_error: None,
    };
    capture.invalidate()?;
    relocation::persist(&path, &journal)?;
    report.journal = Some(path.clone());
    // From this point a transport failure cannot establish that nothing changed.
    report.status = "unresolved".into();
    client
        .call(
            "thread/settings/update",
            json!({"threadId":request.id,"cwd":target}),
        )
        .await
        .map_err(|error| format!("Live directory update failed: {error}"))?;
    for _ in 0..50 {
        let after = settings(client, &request.id).await?;
        if after["thread"]["id"] != request.id
            || after["thread"]["createdAt"].as_i64() != Some(session.created_at)
        {
            return live_conflict(
                &path,
                journal,
                "Session identity changed during relocation; inspect the journal.".into(),
            );
        }
        if invariant_settings(&after) != journal.settings {
            return live_conflict(
                &path,
                journal,
                "Settings changed concurrently or during relocation; inspect the journal.".into(),
            );
        }
        if after["cwd"].as_str() == target.to_str() {
            if let Err(error) = relocation::simple_permissions(&after, target, profile) {
                return live_conflict(&path, journal, error.to_string());
            }
            let read = client
                .call(
                    "thread/read",
                    json!({"threadId":request.id,"includeTurns":false}),
                )
                .await?;
            if at_destination(&read["thread"], session, target)
                && saved_at_destination(binary, source, session, target, false).await?
            {
                if let Some(transcript) = &journal.transcript {
                    transcript.apply(&capture, target).await?;
                }
                journal.phase = "complete".into();
                relocation::persist(&path, &journal)?;
                report.status = "moved".into();
                return Ok(());
            }
        } else if after["cwd"].as_str() != old.to_str() {
            return live_conflict(
                &path,
                journal,
                "Session moved to a different directory concurrently; inspect the journal.".into(),
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("Native directory verification did not settle; inspect the journal before retrying.".into())
}

fn live_conflict(path: &Path, mut journal: LiveJournal, error: String) -> Result<(), String> {
    journal.verification_error = Some(error.clone());
    relocation::persist(path, &journal)?;
    Err(error)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct LiveReview {
    settings: Value,
    transcript: Option<relocation::TranscriptRelink>,
    profile: crate::relocation_profile::Profile,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum RootMove {
    Live(LiveReview),
    Exclusive(relocation::Preview),
}

impl RootMove {
    pub(crate) fn description(&self) -> String {
        let (mode, profile, effect) = match self {
            Self::Live(review) => (
                "Move through the loaded session",
                review.profile,
                review.transcript.as_ref(),
            ),
            Self::Exclusive(review) => (
                "Move the saved session",
                review.profile,
                review.transcript.as_deref(),
            ),
        };
        let files = effect.map_or_else(
            || "Project files stay where they are.".into(),
            |t| t.description(),
        );
        format!("{mode}\nPermissions: {}\n{files}", profile.label())
    }
}

pub(crate) async fn review_root(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    session: &SessionSummary,
    target: &Path,
) -> Result<RootMove, String> {
    if !session.archived
        && let Ok(mut owner) = OperationalClient::connect(binary, source.clone()).await
        && owner.is_loaded(&session.key.native_id).await?
    {
        let request = Request {
            id: session.key.native_id.clone(),
            target: target.into(),
            from: session.cwd.clone(),
            live: true,
            dry_run: true,
        };
        let mut report = Report::failure(target.into(), String::new());
        live(
            binary,
            source,
            state,
            &request,
            &mut report,
            session,
            &mut owner,
            None,
        )
        .await?;
        return Ok(RootMove::Live(
            report.review.ok_or("Missing live settings preview")?,
        ));
    }
    let review = relocation::preview_with_transcript(binary, source, state, session, target.into())
        .await
        .map_err(|e| e.to_string())?;
    if review.profile == crate::relocation_profile::Profile::Unknown {
        return Err("Unverified permission profile on the selected session.".into());
    }
    Ok(RootMove::Exclusive(review))
}

pub(crate) async fn move_root(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    session: &SessionSummary,
    target: &Path,
    review: &RootMove,
    coordination: &crate::folder_move::CoordinationLock,
) -> Result<(), String> {
    match review {
        RootMove::Exclusive(plan) => {
            let pending = relocation::pending(state)?
                .into_iter()
                .find(|j| j.preview.key == session.key);
            if pending
                .as_ref()
                .is_some_and(|j| j.preview.target != target || j.preview.old != plan.old)
            {
                return Err("Another saved relocation is pending.".into());
            }
            if pending.is_none()
                && saved_at_destination(binary, source, session, target, session.archived).await?
            {
                return Ok(());
            }
            relocation::execute_family_root(
                binary,
                source,
                state,
                plan.clone(),
                pending.is_some(),
                coordination,
            )
            .await
            .map_err(|e| e.to_string())
        }
        RootMove::Live(expected) => {
            let mut client = OperationalClient::connect(binary, source.clone()).await?;
            client.validate_server_home(&source.home)?;
            if !client.is_loaded(&session.key.native_id).await? {
                return Err(
                    "The reviewed session is no longer loaded. Review its ownership before moving."
                        .into(),
                );
            }
            let mut pending = unfinished_live_moves(state)?
                .into_iter()
                .filter(|(_, j)| j.key == session.key);
            let pending_move = pending.next();
            if pending.next().is_some() {
                return Err("Multiple unfinished live moves refer to the reviewed session.".into());
            }
            if let Some((_, j)) = &pending_move
                && (j.schema_version != 1
                    || j.phase != "updating"
                    || j.destination != target
                    || j.created_at != Some(session.created_at)
                    || session.cwd.as_ref() != Some(&j.old)
                    || j.verification_error.is_some()
                    || j.settings != expected.settings
                    || j.transcript != expected.transcript)
            {
                return Err("The pending live move conflicts with the family review.".into());
            }
            if saved_at_destination(binary, source, session, target, session.archived).await? {
                let after = settings(&mut client, &session.key.native_id).await?;
                if !at_destination(&after["thread"], session, target)
                    || after["cwd"].as_str() != target.to_str()
                    || invariant_settings(&after) != expected.settings
                {
                    return Err("Live readback disagrees with the reviewed session.".into());
                }
                relocation::simple_permissions(&after, target, expected.profile)
                    .map_err(|e| e.to_string())?;
                if let Some((path, mut j)) = pending_move {
                    if let Some(effect) = &j.transcript {
                        effect
                            .apply(
                                &crate::capture::Store::new(state).lock(&session.key)?,
                                target,
                            )
                            .await?;
                    }
                    j.phase = "complete".into();
                    relocation::persist(&path, &j)?;
                }
                return Ok(());
            }
            // A crash can precede the native write. Reuse that journal only
            // after verifying the saved, live and transcript preconditions again.
            if pending_move.is_some()
                && !saved_at_destination(
                    binary,
                    source,
                    session,
                    session.cwd.as_deref().ok_or("Missing original directory")?,
                    session.archived,
                )
                .await?
            {
                return Err("The pending live move is in neither reviewed directory.".into());
            }
            let request = Request {
                id: session.key.native_id.clone(),
                target: target.into(),
                from: session.cwd.clone(),
                live: true,
                dry_run: false,
            };
            let mut report = Report::failure(target.into(), String::new());
            live(
                binary,
                source,
                state,
                &request,
                &mut report,
                session,
                &mut client,
                Some((
                    expected,
                    pending_move.as_ref().map(|(path, _)| path.as_path()),
                )),
            )
            .await
        }
    }
}
