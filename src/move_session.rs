//! Scriptable relocation. Live moves update the owning daemon, never acquire a second writer.
pub mod recovery;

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

impl LiveJournal {
    async fn verify(
        &self,
        binary: &Path,
        source: &SourceConfig,
        session: &SessionSummary,
    ) -> Result<(), String> {
        if self.schema_version != 1 || self.phase != "updating" {
            return Err("Unsupported unfinished live relocation journal.".into());
        }
        if self.key != session.key
            || self
                .created_at
                .is_some_and(|created| created != session.created_at)
        {
            return Err("The live session identity changed.".into());
        }
        if let Some(error) = &self.verification_error {
            return Err(error.clone());
        }
        if !saved_at_destination(binary, source, session, &self.destination, false).await? {
            return Err("The attempted live update has not been verified at the destination. Inspect the journal and saved session before cleanup.".into());
        }
        Ok(())
    }

    async fn complete(mut self, state: &Path, path: &Path) -> Result<(), String> {
        if let Some(transcript) = &self.transcript {
            let lock = crate::capture::Store::new(state).lock(&self.key)?;
            transcript.apply(&lock, &self.destination).await?;
        }
        self.phase = "complete".into();
        relocation::persist(path, &self)
    }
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

pub(crate) fn live_in_tree(state: &Path, root: &Path) -> Result<bool, String> {
    Ok(unfinished_live_moves(state)?
        .iter()
        .any(|(_, j)| j.old.starts_with(root) || j.destination.starts_with(root)))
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
    pub recovery: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript_change: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family_review: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub process_review: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_clients_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_blockers_token: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub process_result: String,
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
            recovery: None,
            transcript_change: None,
            family_review: None,
            process_review: String::new(),
            end_clients_token: None,
            stop_blockers_token: None,
            process_result: String::new(),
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
    pub family: bool,
    pub dry_run: bool,
    pub end_clients: Option<String>,
    pub stop_blockers: Option<String>,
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
    if report.error.is_some() {
        report.recovery = recovery::hint(state);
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
    let (inventory, diagnostics) = browser.cli_inventory().await;
    let sessions: Vec<_> = inventory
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
    if request.stop_blockers.is_some() && (!request.family || request.dry_run || old == target) {
        return Err("Blocker approval requires a pending family move.".into());
    }
    if request.family || session.attached_to_thread_id.is_some() {
        return move_family(binary, source, state, request, report, &session).await;
    }
    let mut processes = crate::move_processes::Review::default();
    let original = if old == target {
        request.from.as_deref().unwrap_or(old)
    } else {
        old
    };
    processes.add(&session.key, session.created_at, original, &target);
    processes.refresh(&source.home);
    review_processes(request, report, &mut processes)?;
    move_single(binary, source, state, request, report, session, target).await?;
    if !request.dry_run {
        report.process_result = processes.finish(&source.home).await.text;
    }
    Ok(())
}

fn review_processes(
    request: &Request,
    report: &mut Report,
    review: &mut crate::move_processes::Review,
) -> Result<(), String> {
    let approval = review.approve(request.end_clients.as_deref());
    report.process_review = review.cli_description();
    if request.dry_run {
        report.end_clients_token = review.token();
    }
    approval
}

async fn move_single(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    request: &Request,
    report: &mut Report,
    session: SessionSummary,
    target: PathBuf,
) -> Result<(), String> {
    let old = session.cwd.as_deref().ok_or("Session has no directory")?;
    let coordination = crate::folder_move::lock_for_family(state)?;
    crate::family_relink::check_key(state, &session.key)?;
    crate::family_relink::check_paths(state, old, &target)?;
    let mut pending = unfinished_live_moves(state)?
        .into_iter()
        .filter(|(_, journal)| journal.key == session.key);
    if let Some((path, journal)) = pending.next() {
        report.journal = Some(path.clone());
        report.status = "unresolved".into();
        if pending.next().is_some() {
            return Err("Multiple unfinished live moves for this session. Inspect the live relocation journals.".into());
        }
        if journal.destination != target
            || request
                .from
                .as_ref()
                .is_some_and(|from| !same_path(from, &journal.old))
        {
            return Err(
                "Retry the original live move with the journal's source and destination.".into(),
            );
        }
        journal.verify(binary, source, &session).await?;
        report.transcript_change = journal.transcript.as_ref().map(|plan| plan.description());
        if !request.dry_run {
            journal.complete(state, &path).await?;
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

async fn move_family(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    request: &Request,
    report: &mut Report,
    session: &SessionSummary,
) -> Result<(), String> {
    use crate::family_relink;
    let old = session.cwd.as_deref().ok_or("Missing session directory")?;
    let target = &report.destination;
    if request
        .from
        .as_ref()
        .is_some_and(|from| !same_path(from, old))
        && old != target
    {
        return Err("Session is no longer in --from; refusing to move it.".into());
    }
    if let Err(e) = family_relink::check_key(state, &session.key) {
        report.status = "unresolved".into();
        return Err(e);
    }
    if request.live && (session.archived || session.attached_to_thread_id.is_some()) {
        return Err("--live requires an unarchived root session.".into());
    }
    if old == target {
        let _guard = crate::folder_move::lock_for_family(state)?;
        family_relink::check_key(state, &session.key)?;
        if request.live {
            let mut client = OperationalClient::connect(binary, source.clone()).await?;
            client.validate_server_home(&source.home)?;
            if !client.is_loaded(&request.id).await? {
                return Err("The shared daemon does not own this session.".into());
            }
        }
        let current = crate::family_inventory::current(binary, source, &request.id).await?;
        if current.key != session.key
            || current.created_at != session.created_at
            || current.cwd != session.cwd
            || current.archived != session.archived
            || current.attached_to_thread_id != session.attached_to_thread_id
        {
            return Err("Native session readback disagrees on the destination.".into());
        }
        if request.family {
            let members =
                crate::family_inventory::discover(binary, source, session, target).await?;
            for member in members.iter().skip(1) {
                if member.session.cwd.as_ref() != Some(&member.target)
                    || (member.target != *target
                        && request
                            .from
                            .as_ref()
                            .is_some_and(|from| same_path(from, &member.target)))
                {
                    return Err(format!(
                        "Child {} still needs relocation. Review it in the workspace.",
                        member.session.key.native_id
                    ));
                }
            }
        }
        let mut processes = crate::move_processes::Review::default();
        if let Some(from) = &request.from {
            processes.add(&session.key, session.created_at, from, target);
            processes.refresh(&source.home);
        }
        review_processes(request, report, &mut processes)?;
        report.status = "already_at_destination".into();
        if !request.dry_run {
            report.process_result = processes.finish(&source.home).await.text;
        }
        return Ok(());
    }
    if let Some(parent) = &session.attached_to_thread_id {
        let owner = crate::family_inventory::current(binary, source, parent).await?;
        if owner.cwd.as_deref() != Some(target) {
            return Err(format!(
                "Side chat belongs to {parent}. Move the parent with --family to this destination first."
            ));
        }
    }
    let mut plan = family_relink::preview(binary, source, state, session, target).await?;
    report.family_review = Some(plan.session_review());
    if plan.destination() != target {
        return Err("The managed conversation must follow its parent’s directory.".into());
    }
    let token = plan.check_cli(
        request.live,
        request.family,
        request.dry_run,
        request.stop_blockers.as_deref(),
    )?;
    if request.dry_run {
        report.stop_blockers_token = token;
    }
    review_processes(request, report, &mut plan.processes)?;
    let processes = plan.processes.clone();
    if request.dry_run {
        report.status = "preview".into();
        return Ok(());
    }
    report.status = "unresolved".into();
    report.journal = Some(plan.path(state));
    family_relink::execute(binary, source, state, plan, false).await?;
    report.status = "moved".into();
    report.process_result = processes.finish(&source.home).await.text;
    Ok(())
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
    if relocation::pending(state)?
        .iter()
        .any(|j| j.preview.key == session.key)
    {
        return Err("Recover unfinished folder/session relocations before moving live.".into());
    }
    let target = report.destination.as_path();
    client.validate_server_home(&source.home)?;
    // Override-free resume attaches to the existing runtime; it starts no model turn.
    let before = settings(client, &request.id).await?;
    let old = session.cwd.as_deref().ok_or("Session has no directory")?;
    crate::family_relink::check_paths(state, old, target)?;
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
    pub(crate) fn reviewed_profile(&self) -> crate::relocation_profile::Profile {
        match self {
            Self::Live(r) => r.profile,
            Self::Exclusive(r) => r.profile,
        }
    }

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
            family: false,
            dry_run: true,
            end_clients: None,
            stop_blockers: None,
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
            relocation::execute_coordinated(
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
                family: false,
                dry_run: false,
                end_clients: None,
                stop_blockers: None,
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
