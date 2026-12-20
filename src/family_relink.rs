//! Workspace relocation of a reviewed native conversation family.
use crate::{
    capture::Store,
    config::SourceConfig,
    domain::SessionSummary,
    family_child::{self, ChildPhase, ChildReview},
    family_inventory::{self, Member, Relation},
    move_session::{self, RootMove},
    providers::codex_standalone::move_client,
    relocation::{self, TranscriptRelink},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Operation {
    Keep,
    Root(RootMove),
    Child {
        review: Box<ChildReview>,
        transcript: Option<TranscriptRelink>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    member: Member,
    operation: Operation,
    phase: ChildPhase,
    moved: bool,
    complete: bool,
    archive_open: bool,
    // A recovery review can observe a move before its acknowledgement.
    // Keep that observation separate from the durable checkpoint.
    #[serde(skip)]
    observed: Option<(PathBuf, bool)>,
}

impl Entry {
    fn at_destination(&self) -> bool {
        self.observed
            .as_ref()
            .is_some_and(|(cwd, _)| cwd == &self.member.target)
    }

    fn may_stop_child(&self) -> bool {
        !self.complete && (self.member.session.archived || (!self.moved && !self.at_destination()))
    }

    fn matches_creation(&self, current: &SessionSummary) -> bool {
        current.created_at == self.member.session.created_at
            || matches!(&self.operation, Operation::Child{review,..}
                if matches!(self.phase,ChildPhase::Resuming|ChildPhase::Verified|ChildPhase::RestoringArchive|ChildPhase::Complete)
                && review.rollout_times.get(&current.key.native_id) == Some(&current.created_at))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    #[serde(skip)]
    pub(crate) processes: crate::move_processes::Review,
    format: u32,
    operation_id: String,
    home: PathBuf,
    entries: Vec<Entry>,
    revision: u64,
    finished: bool,
}

impl Plan {
    pub(crate) fn operation_id(&self) -> &str {
        &self.operation_id
    }

    pub(crate) fn keep_read_only(&self) -> bool {
        self.entries.iter().any(
            |e| matches!(&e.operation, Operation::Child { review, .. } if review.keep_read_only),
        )
    }

    pub(crate) fn progress(&self) -> serde_json::Value {
        let members: Vec<_> = self.entries.iter().map(|e| serde_json::json!({
            "key": e.member.session.key, "from": e.member.session.cwd, "destination": e.member.target,
            "relation": e.member.relation, "archived": e.member.session.archived,
            "phase": e.phase, "moved": e.moved, "complete": e.complete,
            "restore_archive": e.archive_open,
            "current_directory": e.observed.as_ref().map(|o| &o.0),
            "currently_archived": e.observed.as_ref().map(|o| o.1),
        })).collect();
        serde_json::json!({
            "id": self.operation_id, "kind": "family", "revision": self.revision,
            "members": members, "moved": self.entries.iter().filter(|e| e.moved).count(),
            "verified": self.entries.iter().filter(|e| e.complete).count(),
        })
    }

    pub fn selected(&self) -> &SessionSummary {
        &self.entries[0].member.session
    }
    pub(crate) fn selected_has_parent(&self) -> bool {
        self.entries[0].member.parent.is_some()
    }
    pub fn destination(&self) -> &Path {
        &self.entries[0].member.target
    }
    pub(crate) fn check_cli(
        &mut self,
        live: bool,
        family: bool,
        preview: bool,
        approval: Option<&str>,
    ) -> Result<Option<String>, String> {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        let mut blocked = false;
        self.selected().key.hash(&mut hash);
        self.destination().hash(&mut hash);
        if live
            && !matches!(
                self.entries[0].operation,
                Operation::Root(RootMove::Live(_))
            )
        {
            return Err("--live requires a root session owned by the shared Codex daemon.".into());
        }
        for entry in &mut self.entries {
            if !entry.may_stop_child() {
                continue;
            }
            let Operation::Child { review, .. } = &mut entry.operation else {
                continue;
            };
            if !family && entry.member.depth > 0 {
                return Err("Moving descendants requires --family.".into());
            }
            if review.turn.is_none() && review.commands.is_empty() {
                continue;
            }
            let id = &review.child.key.native_id;
            if !family || (!preview && approval.is_none()) {
                return Err(format!(
                    "Child {id} has active work. Review --family --dry-run before using --stop-blockers."
                ));
            }
            if !preview && std::env::var("CODEX_THREAD_ID").as_ref() == Ok(id) {
                return Err(
                    "This child is requesting the move. Run from the parent or another terminal."
                        .into(),
                );
            }
            review.blocker_writer = Some(
                crate::providers::codex_standalone::exact_writer(&self.home, id)?
                    .ok_or("Cannot verify the blocking writer.")?,
            );
            review.check_writer(&self.home)?;
            serde_json::to_vec(&review)
                .map_err(|e| e.to_string())?
                .hash(&mut hash);
            blocked = true;
        }
        let token = blocked.then(|| format!("{:016x}", hash.finish()));
        if !preview && token.as_deref() != approval {
            return Err("Blocking work changed. Review --family --dry-run again.".into());
        }
        Ok(token)
    }

    fn review_processes(&mut self) {
        let mut review = crate::move_processes::Review::default();
        for entry in &self.entries {
            if entry.moved
                || entry.at_destination()
                || matches!(&entry.operation, Operation::Child{review,..} if review.keep_read_only)
            {
                continue;
            }
            let member = &entry.member;
            if let Some(old) = &member.session.cwd {
                review.add(
                    &member.session.key,
                    member.session.created_at,
                    old,
                    &member.target,
                );
            }
        }
        review.refresh(&self.home);
        self.processes = review;
    }

    pub fn review_text(&self) -> String {
        [self.session_review(), self.processes.description()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(crate) fn session_review(&self) -> String {
        let mut rows = Vec::new();
        if self.keep_read_only() {
            rows.push("Keep read-only permissions? The parent and side chat are already at the destination. Resume relink verifies the move without restoring workspace write access.".into());
        }
        if let Some(parent) = &self.entries[0].member.parent {
            rows.push(format!(
                "Destination from parent {parent}: {}",
                self.destination().display()
            ));
        }
        for entry in &self.entries {
            let m = &entry.member;
            let action = match &entry.operation {
                Operation::Keep if m.target == self.destination() => "Already at destination",
                Operation::Keep => "Keep in current checkout",
                _ if entry.complete => "Verified",
                Operation::Child { review, .. } if review.keep_read_only => "Verify at destination",
                _ if entry.moved => "Already moved",
                _ if entry.at_destination() => "Verify at destination",
                _ => "Move",
            };
            let kind = match m.relation {
                Relation::Root => "Conversation",
                Relation::Spawned => "Subagent",
                Relation::Attached => "Side chat",
            };
            rows.push(format!(
                "{}{} · {} · {}{} ({})",
                "  ".repeat(m.depth.min(12)),
                m.session.title,
                kind,
                action,
                if m.session.archived {
                    " · archived"
                } else {
                    ""
                },
                m.session.key.native_id
            ));
            let old = m.session.cwd.as_deref().unwrap_or(Path::new("?"));
            if old == m.target {
                rows.push(format!("  {}", old.display()));
            } else {
                rows.push(format!("  {} → {}", old.display(), m.target.display()));
            }
            if entry.complete || entry.moved && !entry.archive_open && !m.session.archived {
                continue;
            }
            match &entry.operation {
                Operation::Root(_) if entry.archive_open => {
                    rows.push("  Restore parent archive".into())
                }
                Operation::Root(review) => rows.push(review.description()),
                Operation::Child { review, transcript } => {
                    if !entry.at_destination()
                        && !review.keep_read_only
                        && (!review.parent_loaded || m.depth == 0)
                    {
                        let action = if review.parent_loaded {
                            "Parent"
                        } else {
                            "Load parent"
                        };
                        rows.push(format!(
                            "  {action} · {} ({})",
                            review.parent.title, review.parent.key.native_id
                        ));
                    }
                    rows.push(format!("  Permissions · {}", review.profile.label()));
                    if entry.at_destination() && m.session.archived {
                        rows.push("  Restore child archive".into());
                    } else if !entry.at_destination() && review.loaded && !review.keep_read_only {
                        rows.push("  Temporarily archive and reopen this child.".into());
                    }
                    if entry.may_stop_child() {
                        if let Some(turn) = &review.turn {
                            rows.push(format!("  Stop turn {turn}"));
                        }
                        for command in &review.commands {
                            rows.push(format!(
                                "  Stop command {} · {} · {}",
                                command.process_id, command.command, command.cwd
                            ));
                        }
                    }
                    if !entry.moved
                        && let Some(effect) = transcript
                    {
                        rows.push(effect.description());
                    }
                }
                Operation::Keep => {}
            }
        }
        rows.join("\n")
    }
}

pub(crate) fn path(state: &Path) -> PathBuf {
    state.join("family-relink.json")
}
pub(crate) fn pending(state: &Path) -> Result<Option<Plan>, String> {
    let bytes = match fs::read(path(state)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let plan: Plan = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Cannot read family relink journal: {e}"))?;
    if plan.format != 1 || plan.entries.is_empty() {
        return Err("Invalid family relink journal".into());
    }
    Ok((!plan.finished).then_some(plan))
}

fn save(state: &Path, plan: &mut Plan) -> Result<(), String> {
    plan.revision += 1;
    relocation::persist(&path(state), plan)
}

fn check_other_operations(state: &Path) -> Result<(), String> {
    if crate::folder_move::pending(state)?.is_some()
        || crate::worktree_discard::pending(state)?.is_some()
        || !relocation::pending(state)?.is_empty()
    {
        return Err("Recover the unfinished move or discard first.".into());
    }
    move_session::require_no_pending_live(state, |_| true)
}

// Spawned children resume with the parent's workspace. Reject a read-only
// child before closing the standalone client or changing the parent directory.
async fn check_workspace_inheritance(
    binary: &Path,
    source: &SourceConfig,
    root: &relocation::Preview,
    members: &[Member],
) -> Result<(), String> {
    if !root.unnamed_workspace && root.profile != crate::relocation_profile::Profile::Workspace {
        return Ok(());
    }
    let children = members
        .iter()
        .filter(|m| {
            m.relation == Relation::Spawned
                && m.parent.as_ref() == Some(&root.key.native_id)
                && m.session.cwd.as_ref() != Some(&m.target)
        })
        .collect::<Vec<_>>();
    if children.is_empty() {
        return Ok(());
    }
    let mut catalog = crate::providers::codex::Rpc::start(binary, &source.home)
        .await
        .map_err(|e| e.to_string())?;
    for member in children {
        let thread = relocation::read(&mut catalog, &member.session.key.native_id).await?;
        let saved = relocation::load_settings(source, &thread, true).await?;
        if !saved
            .permission_profile
            .pointer("/file_system/entries")
            .and_then(|e| e.as_array())
            .is_some_and(|rules| {
                rules.iter().any(|e| {
                    e["access"] == "write"
                        && ((saved.cwd.is_string() && e["path"]["path"] == saved.cwd)
                            || e["path"]["value"]["kind"] == "project_roots")
                })
            })
        {
            return Err(format!(
                "Child {} has different workspace permissions. Moving it would risk granting write access.",
                member.session.key.native_id
            ));
        }
    }
    catalog.close().await;
    Ok(())
}

pub(crate) async fn review_client(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    selected: &SessionSummary,
    target: &Path,
    approval: Option<&move_client::Review>,
) -> Result<Option<move_client::Review>, String> {
    let _lock = crate::folder_move::lock(state)?;
    check_other_operations(state)?;
    if selected.cwd.as_deref() == Some(target) {
        return Ok(None);
    }
    let Some(client) = move_client::inspect(binary, source, selected)? else {
        if approval.is_some() {
            return Err("Client ownership changed. Review the move again.".into());
        }
        return Ok(None);
    };
    let current = family_inventory::current(binary, source, &selected.key.native_id).await?;
    if current.key != selected.key
        || current.created_at != selected.created_at
        || current.cwd != selected.cwd
        || current.archived != selected.archived
        || current.updated_at != selected.updated_at
        || fs::canonicalize(target).as_deref().ok() != Some(target)
        || !target.is_dir()
    {
        return Err("Session or destination changed. Review the move again.".into());
    }
    let RootMove::Exclusive(root) =
        move_session::review_root(binary, source, state, &current, target).await?
    else {
        return Err("Session ownership changed. Review the move again.".into());
    };
    let members = family_inventory::discover(binary, source, &current, target).await?;
    let review = client.review(&members, target)?;
    check_workspace_inheritance(binary, source, &root, &members).await?;
    if let Some(approved) = approval {
        if approved != &review {
            return Err("Client or work changed. Review the move again.".into());
        }
        move_client::close(binary, source, &current, &approved.client).await?;
        return Ok(None);
    }
    Ok(Some(review))
}

pub async fn preview(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    selected: &SessionSummary,
    target: &Path,
) -> Result<Plan, String> {
    let _lock = crate::folder_move::lock(state)?;
    check_other_operations(state)?;
    let members = family_inventory::discover(binary, source, selected, target).await?;
    let mut entries: Vec<Entry> = Vec::new();
    for member in &members {
        let entry = review_entry(binary, source, state, member.clone(), &entries).await?;
        if let Operation::Root(RootMove::Exclusive(root)) = &entry.operation {
            check_workspace_inheritance(binary, source, root, &members).await?;
        }
        entries.push(entry);
    }
    if entries
        .iter()
        .all(|e| matches!(e.operation, Operation::Keep))
    {
        return Err(
            "The conversation and its family are already in their reviewed folders.".into(),
        );
    }
    let mut plan = Plan {
        processes: Default::default(),
        format: 1,
        operation_id: format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_nanos()
        ),
        home: source.home.clone(),
        entries,
        revision: 0,
        finished: false,
    };
    plan.review_processes();
    Ok(plan)
}

async fn review_entry(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    member: Member,
    entries: &[Entry],
) -> Result<Entry, String> {
    let old = member
        .session
        .cwd
        .as_deref()
        .ok_or("Missing saved folder")?;
    let operation = if old == member.target {
        Operation::Keep
    } else {
        match member.relation {
            Relation::Root => Operation::Root(
                move_session::review_root(binary, source, state, &member.session, &member.target)
                    .await?,
            ),
            Relation::Attached | Relation::Spawned => {
                let parent = match entries
                    .iter()
                    .find(|e| Some(&e.member.session.key.native_id) == member.parent.as_ref())
                {
                    Some(e) => e.member.session.clone(),
                    None => family_inventory::parent_summary(binary, source, &member).await?,
                };
                if parent.archived && member.depth == 0 {
                    return Err(format!(
                        "Select the archived parent {} to review its temporary restoration with its children.",
                        parent.title
                    ));
                }
                let review =
                    family_child::review(binary, source, &member.session, &parent, &member.target)
                        .await?;
                let transcript = relocation::transcript::preview(
                    state,
                    &member.session.key,
                    old,
                    &member.target,
                )
                .await?;
                Operation::Child {
                    review: Box::new(review),
                    transcript,
                }
            }
        }
    };
    Ok(Entry {
        member,
        operation,
        phase: ChildPhase::default(),
        moved: false,
        complete: false,
        archive_open: false,
        observed: None,
    })
}

// Use the original source folders to decide what follows. Rediscovery after a
// partial move is for checking identity, membership and current location only.
async fn validate_family(binary: &Path, source: &SourceConfig, plan: &Plan) -> Result<(), String> {
    if source.home != plan.home || source.id != plan.selected().key.source_id {
        return Err("The selected Codex source changed.".into());
    }
    let root = family_inventory::current(binary, source, &plan.selected().key.native_id).await?;
    let current = family_inventory::discover(binary, source, &root, plan.destination()).await?;
    if current.len() != plan.entries.len() {
        return Err("The conversation family changed. Review its members again.".into());
    }
    for e in &plan.entries {
        let m = &e.member;
        let now = current
            .iter()
            .find(|now| now.session.key == m.session.key)
            .ok_or("Family membership changed. Review the move again.")?;
        if now.parent != m.parent || now.relation != m.relation || !e.matches_creation(&now.session)
        {
            return Err(format!(
                "The parent or identity of {} changed.",
                m.session.title
            ));
        }
        let old = now.session.cwd == m.session.cwd;
        let dest = now.session.cwd.as_ref() == Some(&m.target);
        if (!old && !dest)
            || (e.moved && !dest)
            || (plan.revision == 0
                && (!old || now.session.archived != m.session.archived || now.target != m.target))
        {
            return Err(format!(
                "{} changed folders or archive state. Review the move again.",
                m.session.title
            ));
        }
    }
    Ok(())
}

async fn set_parent_archive(
    binary: &Path,
    source: &SourceConfig,
    entry: &Entry,
    archive: bool,
) -> Result<(), String> {
    use crate::providers::{
        codex_live::OperationalClient,
        codex_release::{LiveWork, inspect_live_work},
    };
    let mut current =
        family_inventory::current(binary, source, &entry.member.session.key.native_id).await?;
    if current.key != entry.member.session.key
        || !entry.matches_creation(&current)
        || current.cwd.as_ref() != Some(&entry.member.target)
    {
        return Err("Archived parent changed since review.".into());
    }
    if current.archived == archive {
        return Ok(());
    }
    if archive {
        match inspect_live_work(binary, source, &current).await? {
            LiveWork::Unloaded => {}
            LiveWork::Idle(commands) if commands.is_empty() => {}
            _ => {
                return Err(format!(
                    "{} has new work. Finish or stop it before restoring its archive state.",
                    current.title
                ));
            }
        }
    }
    let mut owner = OperationalClient::connect(binary, source.clone()).await?;
    owner.validate_server_home(&source.home)?;
    let method = if archive {
        "thread/archive"
    } else {
        "thread/unarchive"
    };
    owner
        .call(
            method,
            serde_json::json!({"threadId":current.key.native_id}),
        )
        .await?;
    current =
        family_inventory::current(binary, source, &entry.member.session.key.native_id).await?;
    if current.archived != archive
        || !entry.matches_creation(&current)
        || current.cwd.as_ref() != Some(&entry.member.target)
    {
        return Err("Parent archive transition could not be verified.".into());
    }
    Ok(())
}

pub async fn review_recovery(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    mut plan: Plan,
) -> Result<Plan, String> {
    let root = family_inventory::current(binary, source, &plan.selected().key.native_id).await?;
    let current = family_inventory::discover(binary, source, &root, plan.destination()).await?;
    let mut original = std::mem::take(&mut plan.entries);
    for mut member in current {
        if let Some(index) = original
            .iter()
            .position(|e| e.member.session.key == member.session.key)
        {
            let mut entry = original.remove(index);
            entry.observed = member.session.cwd.map(|cwd| (cwd, member.session.archived));
            plan.entries.push(entry);
            continue;
        }
        let parent = plan
            .entries
            .iter()
            .find(|e| Some(&e.member.session.key.native_id) == member.parent.as_ref())
            .ok_or("A new family member has an unknown parent.")?;
        let folder = member
            .session
            .cwd
            .as_ref()
            .ok_or("New family member has an unknown folder.")?;
        if parent.member.session.cwd.as_ref() == Some(folder)
            || !folder.try_exists().map_err(|e| e.to_string())?
        {
            member.target = parent.member.target.clone();
        }
        let entry = review_entry(binary, source, state, member, &plan.entries).await?;
        plan.entries.push(entry);
    }
    if !original.is_empty() {
        return Err("A reviewed conversation left the family. Its saved identity must be resolved before recovery.".into());
    }
    validate_family(binary, source, &plan).await?;
    for entry in &mut plan.entries {
        if entry.complete {
            continue;
        }
        match &mut entry.operation {
            Operation::Child { review, .. } => {
                (**review, entry.phase) =
                    family_child::refresh_work(binary, source, review, entry.phase).await?;
            }
            Operation::Root(review) if !entry.moved && root.cwd == entry.member.session.cwd => {
                // A crash can leave the family record before the root move starts.
                // Review its current owner again unless a native move already has a journal.
                let exclusive = relocation::pending(state)?
                    .iter()
                    .any(|j| j.preview.key == root.key);
                if !exclusive && !move_session::has_pending_live(state, &root.key)? {
                    let fresh = move_session::review_root(
                        binary,
                        source,
                        state,
                        &root,
                        &entry.member.target,
                    )
                    .await?;
                    // Writer acquisition may have persisted a different default.
                    // Recovery must not silently adopt it as the reviewed policy.
                    if review.reviewed_profile() != fresh.reviewed_profile()
                        && !(matches!(review, RootMove::Exclusive(old) if old.unnamed_workspace)
                            && fresh.reviewed_profile()
                                == crate::relocation_profile::Profile::Workspace)
                    {
                        return Err("The saved permission profile changed during relocation. Check the session permissions before continuing recovery.".into());
                    }
                    *review = fresh;
                }
            }
            _ => {}
        }
    }
    plan.review_processes();
    Ok(plan)
}

pub async fn execute(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    plan: Plan,
    recovery: bool,
) -> Result<(), String> {
    let guard = crate::folder_move::lock_for_family(state)?;
    execute_locked(binary, source, state, plan, recovery, &guard).await
}

pub(crate) async fn execute_locked(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    mut plan: Plan,
    recovery: bool,
    guard: &crate::folder_move::CoordinationLock,
) -> Result<(), String> {
    match (pending(state)?, recovery) {
        (Some(saved), true)
            if saved.operation_id == plan.operation_id
                && saved.revision == plan.revision
                && saved.selected().key == plan.selected().key => {}
        (None, false) => check_other_operations(state)?,
        _ => return Err("The family recovery record changed. Open the current review.".into()),
    }
    validate_family(binary, source, &plan).await?;
    for e in &plan.entries {
        if let Operation::Child { review, transcript } = &e.operation
            && e.phase == ChildPhase::default()
            && !e.moved
        {
            if !recovery {
                family_child::recheck(binary, source, review).await?;
            } else {
                let (fresh, _) =
                    family_child::refresh_work(binary, source, review, e.phase).await?;
                if fresh.turn.is_some() && fresh.turn != review.turn
                    || fresh.commands.iter().any(|c| !review.commands.contains(c))
                {
                    return Err("New work appeared. Open the recovery review again.".into());
                }
            }
            let lock = Store::new(state).lock(&e.member.session.key)?;
            TranscriptRelink::verify_preview(
                transcript.as_ref(),
                &lock,
                e.member.session.cwd.as_deref().ok_or("Missing folder")?,
                &e.member.target,
            )
            .await?;
        }
    }
    save(state, &mut plan)?;
    for index in 0..plan.entries.len() {
        if index > 0 && !plan.entries[index].moved {
            validate_family(binary, source, &plan).await?;
        }
        let parent_id = plan.entries[index].member.parent.clone();
        if !plan.entries[index].moved
            && matches!(plan.entries[index].operation, Operation::Child { .. })
            && let Some(parent) = plan
                .entries
                .iter()
                .position(|e| Some(&e.member.session.key.native_id) == parent_id.as_ref())
            && plan.entries[parent].member.session.archived
            && !matches!(plan.entries[parent].operation, Operation::Child { .. })
        {
            if !plan.entries[parent].archive_open {
                plan.entries[parent].archive_open = true;
                save(state, &mut plan)?;
            }
            set_parent_archive(binary, source, &plan.entries[parent], false).await?;
        }
        if plan.entries[index].moved {
            continue;
        }
        let entry = plan.entries[index].clone();
        let m = &entry.member;
        match entry.operation {
            Operation::Keep => {}
            Operation::Root(review) => {
                move_session::move_root(
                    binary, source, state, &m.session, &m.target, &review, guard,
                )
                .await?
            }
            Operation::Child { review, transcript } => {
                let lock = Store::new(state).lock(&m.session.key)?;
                if entry.phase == ChildPhase::default() {
                    TranscriptRelink::verify_preview(
                        transcript.as_ref(),
                        &lock,
                        m.session.cwd.as_deref().ok_or("Missing folder")?,
                        &m.target,
                    )
                    .await?;
                    lock.invalidate()?;
                }
                family_child::execute(binary, source, &review, entry.phase, |phase| {
                    plan.entries[index].phase = phase;
                    save(state, &mut plan)
                })
                .await?;
                if let Some(effect) = transcript {
                    effect.apply(&lock, &m.target).await?;
                }
            }
        }
        plan.entries[index].moved = true;
        save(state, &mut plan)?;
    }
    // Children must finish before their parents return to the archive.
    for index in (0..plan.entries.len()).rev() {
        let entry = plan.entries[index].clone();
        if entry.archive_open {
            set_parent_archive(binary, source, &entry, true).await?;
            plan.entries[index].archive_open = false;
            save(state, &mut plan)?;
        }
        if let Operation::Child { review, .. } = &entry.operation {
            if !entry.complete {
                family_child::restore_archive(binary, source, review, entry.phase, |phase| {
                    plan.entries[index].phase = phase;
                    save(state, &mut plan)
                })
                .await?;
            }
            family_child::verify(binary, source, review, entry.member.session.archived).await?;
        } else {
            let found =
                family_inventory::current(binary, source, &entry.member.session.key.native_id)
                    .await?;
            if found.created_at != entry.member.session.created_at
                || found.cwd.as_ref() != Some(&entry.member.target)
                || found.archived != entry.member.session.archived
            {
                return Err(format!(
                    "Final readback disagrees for {}.",
                    entry.member.session.title
                ));
            }
        }
        if !entry.complete {
            plan.entries[index].complete = true;
            save(state, &mut plan)?;
        }
    }
    validate_family(binary, source, &plan).await?;
    plan.finished = true;
    save(state, &mut plan)
}

/// Exercise the workspace preview without ever approving a close or a move.
#[cfg(all(test, target_os = "linux"))]
#[tokio::test]
#[ignore = "requires an existing standalone session and an explicit destination"]
async fn standalone_preview_only() {
    use crate::{config::source_id, domain::ProviderId};
    let home = PathBuf::from(std::env::var_os("TRACR_TEST_HOME").unwrap());
    let source = SourceConfig {
        id: source_id(&ProviderId("codex".into()), &home),
        home,
    };
    let binary = PathBuf::from(std::env::var_os("TRACR_TEST_CODEX").unwrap());
    let target = PathBuf::from(std::env::var_os("TRACR_TEST_TARGET").unwrap());
    let id = std::env::var("TRACR_TEST_SESSION").unwrap();
    let session = family_inventory::current(&binary, &source, &id)
        .await
        .unwrap();
    let state = tempfile::tempdir().unwrap();
    let review = review_client(&binary, &source, state.path(), &session, &target, None)
        .await
        .unwrap()
        .unwrap();
    println!("{}", review.description());
    let rechecked = review_client(&binary, &source, state.path(), &session, &target, None)
        .await
        .unwrap()
        .unwrap();
    assert!(
        review == rechecked,
        "Client or family changed between previews"
    );
}
