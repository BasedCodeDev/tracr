//! Recovery is selected by journal identity. Never accept replacement paths or
//! a serialized plan from the caller. Preview and resume both review native state.
use super::{LiveJournal, unfinished_live_moves};
use crate::{
    config::SourceConfig, domain::SessionKey, family_inventory, family_relink, folder_move,
    relocation,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(clap::Subcommand)]
pub enum Command {
    /// List outstanding operations without contacting Codex.
    List,
    /// Check an operation against Codex and return its current review token.
    Preview { id: String },
    /// Recheck the preview and complete just this operation.
    Resume {
        id: String,
        #[arg(long)]
        review: String,
        /// Interrupt only the child work identified by this preview's blocker token.
        #[arg(long)]
        stop_blockers: Option<String>,
        /// Accept the reviewed read-only state of already relocated side chats.
        #[arg(long)]
        keep_read_only: bool,
    },
}

// A change detector, like the existing move-session review tokens. The token
// never replaces the journal, source, ownership or native permission checks.
fn token(value: impl Serialize) -> Result<String, String> {
    let mut hash = DefaultHasher::new();
    serde_json::to_vec(&value)
        .map_err(|e| e.to_string())?
        .hash(&mut hash);
    Ok(format!("{:016x}", hash.finish()))
}

enum Operation {
    Family(family_relink::Plan),
    Live(PathBuf, Box<LiveJournal>),
    Exclusive(Box<relocation::Journal>),
}

impl Operation {
    fn key(&self) -> &SessionKey {
        match self {
            Self::Family(p) => &p.selected().key,
            Self::Live(_, j) => &j.key,
            Self::Exclusive(j) => &j.preview.key,
        }
    }

    fn id(&self) -> Result<String, String> {
        Ok(match self {
            Self::Family(p) => p.operation_id().to_owned(),
            Self::Live(_, j) => format!("live-{}", token(&j.key)?),
            Self::Exclusive(j) => format!("exclusive-{}", token(&j.preview.key)?),
        })
    }

    fn summary(&self) -> Result<Value, String> {
        Ok(match self {
            Self::Family(p) => p.progress(),
            Self::Live(_, j) => json!({
                "id": self.id()?, "kind":"live", "key":j.key, "from":j.old,
                "destination":j.destination, "phase":j.phase, "error":j.verification_error,
                "transcript": j.transcript.as_ref().map(|t| t.description()),
            }),
            Self::Exclusive(j) => json!({
                "id": self.id()?, "kind":"exclusive", "key":j.preview.key, "from":j.preview.old,
                "destination":j.preview.target, "phase":j.phase, "archived":j.preview.archived,
                "error":j.failure.as_ref().map(|e| &e.detail),
                "transcript":j.preview.transcript.as_ref().map(|t| t.description()),
            }),
        })
    }
}

fn pending(state: &Path) -> Result<Vec<Operation>, String> {
    // The parent owns any nested root journal. Replaying it separately would
    // skip family membership, archive and transcript reconciliation.
    let families = family_relink::pending(state)?;
    let mut ops = Vec::new();
    for (path, j) in unfinished_live_moves(state)? {
        if !families.iter().any(|p| p.owns(&j.key)) {
            ops.push(Operation::Live(path, Box::new(j)))
        }
    }
    for j in relocation::pending(state)? {
        if !families.iter().any(|p| p.owns(&j.preview.key)) {
            ops.push(Operation::Exclusive(Box::new(j)))
        }
    }
    ops.extend(families.into_iter().map(Operation::Family));
    Ok(ops)
}

#[derive(Default)]
pub(crate) struct Queue {
    pub families: Vec<family_relink::Plan>,
    pub singles: Vec<relocation::Journal>,
    pub live: Vec<String>,
}
impl Queue {
    pub fn len(&self) -> usize {
        self.families.len() + self.singles.len() + self.live.len()
    }
}
pub(crate) fn queue(state: &Path) -> Result<Queue, String> {
    let mut queue = Queue::default();
    for operation in pending(state)? {
        match operation {
            Operation::Family(plan) => queue.families.push(plan),
            Operation::Exclusive(j) => queue.singles.push(*j),
            Operation::Live(..) => queue.live.push(operation.id()?),
        }
    }
    queue.live.sort();
    Ok(queue)
}

pub(crate) fn hint(state: &Path) -> Option<Value> {
    match pending(state) {
        Ok(ops) if !ops.is_empty() => {
            let ids: Vec<_> = ops.iter().filter_map(|op| op.id().ok()).collect();
            Some(json!({"command":"tracr recover list", "operation_ids":ids}))
        }
        Err(e) => Some(json!({"command":"tracr recover list", "error":e})),
        _ => None,
    }
}

pub async fn run(
    binary: &Path,
    sources: &[SourceConfig],
    state: &Path,
    command: Command,
) -> Result<Value, String> {
    let (id, approval, stop, keep) = match command {
        Command::List => {
            let operations = pending(state)?
                .iter()
                .map(Operation::summary)
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(
                json!({"schema_version":1,"status":"listed","operations":operations,"error":null}),
            );
        }
        Command::Preview { id } => (id, None, None, false),
        Command::Resume {
            id,
            review,
            stop_blockers,
            keep_read_only,
        } => (id, Some(review), stop_blockers, keep_read_only),
    };

    let guard = folder_move::lock_for_family(state)?;
    let mut ops = pending(state)?;
    let index = ops
        .iter()
        .position(|op| op.id().as_ref() == Ok(&id))
        .ok_or("No matching pending move. Refresh tracr recover list.")?;
    let op = ops.remove(index);
    match &op {
        Operation::Live(_, j) => family_relink::check_paths(state, &j.old, &j.destination)?,
        Operation::Exclusive(j) => {
            family_relink::check_paths(state, &j.preview.old, &j.preview.target)?
        }
        Operation::Family(_) => {}
    }
    let key = op.key();
    if ops
        .iter()
        .any(|other| other.key() == key || other.id().as_ref() == Ok(&id))
    {
        return Err(
            "Multiple journals refer to this move. Resolve the conflict before recovery.".into(),
        );
    }
    let source = sources
        .iter()
        .find(|s| s.id == key.source_id && key.provider.0 == "codex")
        .ok_or("The original Codex source is not configured.")?;
    let mut out =
        json!({"schema_version":1,"status":"preview","operation":op.summary()?,"error":null});
    let review = |token: &str| -> Result<bool, String> {
        if approval.as_deref().is_some_and(|a| a != token) {
            return Err("Recovery review changed. Preview the operation again.".into());
        }
        Ok(approval.is_some())
    };
    if !matches!(op, Operation::Family(_)) && (stop.is_some() || keep) {
        return Err("Only a reviewed family move can require child approvals.".into());
    }
    match op {
        Operation::Family(saved) => {
            let mut plan = family_relink::review_recovery(binary, source, state, saved).await?;
            let blockers = plan.check_cli(false, true, true, None)?;
            out["operation"] = plan.progress();
            let expected = token(("family", &plan, &out["operation"], &blockers))?;
            out["actions"] = json!(plan.session_review());
            out["process_review"] = json!(plan.processes.cli_description());
            out["stop_blockers_token"] = json!(blockers);
            out["keep_read_only_required"] = json!(plan.keep_read_only());
            out["review_token"] = json!(expected);
            if review(&expected)? {
                if keep != plan.keep_read_only() {
                    return Err(
                        "Read-only approval does not match the preview. Review --keep-read-only."
                            .into(),
                    );
                }
                if stop != blockers {
                    return Err(
                        "Active work approval does not match the preview. Review --stop-blockers."
                            .into(),
                    );
                }
                plan.check_cli(false, true, false, stop.as_deref())?;
                family_relink::execute_locked(binary, source, state, plan, true, &guard).await?;
            }
        }
        Operation::Live(path, j) => {
            let current = family_inventory::current(binary, source, &j.key.native_id).await?;
            if current.cwd.as_ref() != Some(&j.destination)
                || current.archived
                || std::fs::canonicalize(&j.destination).ok().as_ref() != Some(&j.destination)
            {
                return Err(
                    "The live move is unverified. Check the saved destination and archive state."
                        .into(),
                );
            }
            j.verify(binary, source, &current).await?;
            let expected = token(("live", &j, current.created_at))?;
            out["actions"] = json!(
                "Verify the saved destination and finish transcript relocation without repeating the live update."
            );
            out["review_token"] = json!(expected);
            if review(&expected)? {
                j.complete(state, &path).await?;
            }
        }
        Operation::Exclusive(j) => {
            let p = &j.preview;
            let current = family_inventory::current(binary, source, &p.key.native_id).await?;
            if current.key != p.key
                || current.created_at != p.created_at
                || (current.archived && !p.archived)
                || !current
                    .cwd
                    .as_ref()
                    .is_some_and(|cwd| cwd == &p.old || cwd == &p.target)
                || !p.target.is_dir()
                || std::fs::canonicalize(&p.target).ok().as_ref() != Some(&p.target)
            {
                return Err(
                    "The session or destination conflicts with the relocation journal.".into(),
                );
            }
            let expected = token(("exclusive", &j, &current.cwd, current.archived))?;
            out["actions"] = json!(
                "Acquire the exclusive writer, verify settings, finish relocation and restore the recorded archive state."
            );
            out["review_token"] = json!(expected);
            if review(&expected)? {
                tokio::time::timeout(
                    Duration::from_secs(120),
                    relocation::execute_coordinated(binary, source, state, j.preview, true, &guard),
                )
                .await
                .map_err(|_| "Recovery timed out. Preview the saved operation again.")?
                .map_err(|e| e.to_string())?;
            }
        }
    }
    if approval.is_some() {
        return Ok(json!({"schema_version":1,"id":id,"status":"recovered","error":null}));
    }
    Ok(out)
}
