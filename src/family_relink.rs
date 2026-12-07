//! Workspace relocation of a reviewed native conversation family.
use crate::{
    capture::Store,
    config::SourceConfig,
    domain::SessionSummary,
    family_child::{self, ChildPhase, ChildReview},
    family_inventory::{self, Member, Relation},
    move_session::{self, RootMove},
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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    format: u32,
    operation_id: String,
    home: PathBuf,
    entries: Vec<Entry>,
    revision: u64,
    finished: bool,
}

impl Plan {
    pub fn selected(&self) -> &SessionSummary {
        &self.entries[0].member.session
    }
    pub(crate) fn selected_has_parent(&self) -> bool {
        self.entries[0].member.parent.is_some()
    }
    pub fn destination(&self) -> &Path {
        &self.entries[0].member.target
    }
    pub fn review_text(&self) -> String {
        let mut rows = Vec::new();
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
                _ => "Move",
            };
            let kind = match m.relation {
                Relation::Root => "Conversation",
                Relation::Spawned => "Subagent",
                Relation::Attached => "Side chat",
            };
            rows.push(format!(
                "{}{} · {} · {}{}",
                "  ".repeat(m.depth.min(12)),
                m.session.title,
                kind,
                action,
                if m.session.archived {
                    " · archived"
                } else {
                    ""
                }
            ));
            let old = m.session.cwd.as_deref().unwrap_or(Path::new("?"));
            if old == m.target {
                rows.push(format!("  {}", old.display()));
            } else {
                rows.push(format!("  {} → {}", old.display(), m.target.display()));
            }
            match &entry.operation {
                Operation::Root(review) => rows.push(review.description()),
                Operation::Child { review, transcript } => {
                    if !review.parent_loaded || m.depth == 0 {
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
                    if review.loaded {
                        rows.push("  Temporarily archive and reopen this child.".into());
                    }
                    if let Some(turn) = &review.turn {
                        rows.push(format!("  Stop turn {turn}"));
                    }
                    for command in &review.commands {
                        rows.push(format!(
                            "  Stop command {} · {} · {}",
                            command.process_id, command.command, command.cwd
                        ));
                    }
                    if let Some(effect) = transcript {
                        rows.push(effect.description());
                    }
                }
                Operation::Keep => {}
            }
        }
        rows.join("\n")
    }
}

fn path(state: &Path) -> PathBuf {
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
    for member in members {
        let entry = review_entry(binary, source, state, member, &entries).await?;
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
    Ok(Plan {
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
    })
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
        if now.parent != m.parent
            || now.relation != m.relation
            || now.session.created_at != m.session.created_at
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
        || current.created_at != entry.member.session.created_at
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
        || current.created_at != entry.member.session.created_at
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
            plan.entries.push(original.remove(index));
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
                **review = family_child::refresh_work(binary, source, review, entry.phase).await?;
            }
            Operation::Root(review) if !entry.moved && root.cwd == entry.member.session.cwd => {
                // A crash can leave the family record before the root move starts.
                // Review its current owner again unless a native move already has a journal.
                let exclusive = relocation::pending(state)?
                    .iter()
                    .any(|j| j.preview.key == root.key);
                if !exclusive && !move_session::has_pending_live(state, &root.key)? {
                    *review = move_session::review_root(
                        binary,
                        source,
                        state,
                        &root,
                        &entry.member.target,
                    )
                    .await?;
                }
            }
            _ => {}
        }
    }
    Ok(plan)
}

pub async fn execute(
    binary: &Path,
    source: &SourceConfig,
    state: &Path,
    mut plan: Plan,
    recovery: bool,
) -> Result<(), String> {
    let guard = crate::folder_move::lock_for_family(state)?;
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
                let fresh = family_child::refresh_work(binary, source, review, e.phase).await?;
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
                    binary, source, state, &m.session, &m.target, &review, &guard,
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
