//! Native owner operations for one reviewed, parent-managed conversation.
use crate::platform::TracrOpenOptions;
use crate::{
    config::SourceConfig,
    domain::{FolderStatus, RuntimeStatus, SessionSummary, classify_folder},
    providers::{
        codex::{self, Rpc},
        codex_live::OperationalClient,
        codex_release,
        codex_terminals::{self, Terminal},
    },
    relocation,
    relocation_profile::{self, Profile, Settings},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::{sleep, timeout};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ChildReview {
    #[serde(default)]
    pub(crate) keep_read_only: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) rollout_times: BTreeMap<String, i64>,
    #[serde(default)]
    pub(crate) blocker_writer: Option<crate::providers::codex_standalone::Process>,
    pub child: SessionSummary,
    pub parent: SessionSummary,
    pub target: PathBuf,
    pub loaded: bool,
    pub parent_loaded: bool,
    pub turn: Option<String>,
    pub commands: Vec<Terminal>,
    pub profile: Profile,
    attached: bool,
    #[serde(default)]
    standard_workspace: bool,
    settings: Value,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum ChildPhase {
    #[default]
    Reviewed,
    LoadingParent,
    Stopping,
    Archiving,
    Unarchiving,
    Resuming,
    Verified,
    RestoringArchive,
    Complete,
}

fn cwd(session: &SessionSummary) -> Result<&Path, String> {
    session
        .cwd
        .as_deref()
        .ok_or_else(|| "Missing saved session directory.".into())
}

fn context(
    source: &SourceConfig,
    child: &SessionSummary,
    parent: &SessionSummary,
    target: &Path,
) -> Result<(), String> {
    if child.key.source_id != source.id
        || parent.key.source_id != source.id
        || child.key.provider.0 != "codex"
        || parent.key.provider.0 != "codex"
        || parent.key == child.key
    {
        return Err("Invalid Codex parent or source for child relocation.".into());
    }
    if fs::canonicalize(target).ok().as_deref() != Some(target)
        || !target.is_dir()
        || !matches!(
            classify_folder(Some(cwd(child)?)),
            FolderStatus::Available | FolderStatus::Unlinked
        )
    {
        return Err("The child directory or destination is inaccessible or changed.".into());
    }
    Ok(())
}

fn identity(
    thread: &Value,
    session: &SessionSummary,
    times: &BTreeMap<String, i64>,
) -> Result<(), String> {
    if thread["id"].as_str() != Some(&session.key.native_id)
        || !thread["createdAt"].as_i64().is_some_and(|time| {
            time == session.created_at || times.get(&session.key.native_id) == Some(&time)
        })
        || codex::is_guardian(thread)
    {
        return Err("Native conversation identity changed.".into());
    }
    Ok(())
}

fn attached(thread: &Value, parent: &str) -> Result<bool, String> {
    for field in ["parentThreadId", "attachedToThreadId"] {
        if !thread[field].is_null() && thread[field].as_str() != Some(parent) {
            return Err("Native parent relationship changed.".into());
        }
    }
    if thread["attachedToThreadId"].as_str() == Some(parent) {
        // When both fields identify the same parent, use the managed spawn route.
        return Ok(thread["parentThreadId"].is_null());
    }
    if thread["parentThreadId"].as_str() == Some(parent)
        || codex::subagent(thread)
            .and_then(|agent| agent.parent_id)
            .as_deref()
            == Some(parent)
    {
        return Ok(false);
    }
    Err("Codex did not confirm the immediate parent.".into())
}

fn directory(thread: &Value, path: &Path) -> Result<(), String> {
    if thread["cwd"].as_str() != path.to_str() {
        return Err(format!("Native directory differs from {}.", path.display()));
    }
    Ok(())
}

fn environment(thread: &Value, path: &Path) -> Result<(), String> {
    directory(thread, path)?;
    let envs = thread["environments"]
        .as_array()
        .ok_or("Missing native environment.")?;
    if envs.len() != 1
        || envs[0]["environmentId"] != "local"
        || envs[0]["cwd"].as_str() != path.to_str()
        || envs[0]["runtimeWorkspaceRoots"] != json!([path])
    {
        return Err(
            "The session requires a single local environment rooted in its directory.".into(),
        );
    }
    Ok(())
}

/// Record the permission rules with workspace-relative entries, so a changed
/// grant still conflicts even when its location moved with the workspace.
fn settings_snapshot(s: Settings, path: &Path) -> Result<(Profile, Value), String> {
    if s.cwd.as_str() != path.to_str()
        || s.runtime_workspace_roots != json!([path])
        || s.model.as_str().is_none()
        || s.model_provider_id.as_str().is_none()
        || s.approval_policy.is_null()
        || s.approvals_reviewer.is_null()
    {
        return Err("Cannot verify the saved model, approval settings and workspace roots.".into());
    }
    let profile = Profile::from_native(&s.active_permission_profile)?;
    let mut permission = s.permission_profile;
    if permission["type"] != "managed"
        || permission["network"] != "restricted"
        || permission["file_system"]["type"] != "restricted"
    {
        return Err("The managed child has unsupported permissions.".into());
    }
    let entries = permission["file_system"]["entries"]
        .as_array_mut()
        .ok_or("Missing saved filesystem permissions.")?;
    for entry in entries.iter_mut() {
        let access = entry["access"]
            .as_str()
            .ok_or("Missing filesystem access.")?;
        if entry["path"]["type"] == "special" {
            let supported = matches!(
                (entry["path"]["value"]["kind"].as_str(), access),
                (Some("root"), "read") | (Some("tmpdir" | "slash_tmp" | "project_roots"), "write")
            );
            if !supported {
                return Err("Unsupported special filesystem permission.".into());
            }
        } else {
            let absolute = entry["path"]["path"]
                .as_str()
                .ok_or("Unknown filesystem permission.")?;
            let relative = Path::new(absolute)
                .strip_prefix(path)
                .map_err(|_| "Explicit external filesystem permission.")?;
            if !matches!(
                (relative.to_str(), access),
                (Some(""), "write") | (Some(".git" | ".agents" | ".codex" | ".aws"), "read")
            ) {
                return Err("Explicit workspace permission cannot be safely relocated.".into());
            }
            entry["path"] = json!({"workspaceRelative":relative});
        }
    }
    entries.sort_by_cached_key(Value::to_string);
    entries.dedup();
    Ok((
        profile,
        json!({"model":s.model,"modelProvider":s.model_provider_id,"approvalPolicy":s.approval_policy,
        "approvalsReviewer":s.approvals_reviewer,"activePermissionProfile":s.active_permission_profile,"permission":permission}),
    ))
}

async fn recorded(
    source: &SourceConfig,
    thread: &Value,
    path: &Path,
) -> Result<(Profile, Value, bool), String> {
    let file = PathBuf::from(
        thread["path"]
            .as_str()
            .ok_or("Missing native rollout path.")?,
    );
    let id = thread["id"]
        .as_str()
        .ok_or("Missing thread ID.")?
        .to_owned();
    let home = source.home.clone();
    let settings =
        tokio::task::spawn_blocking(move || relocation_profile::child_settings(&home, &file, &id))
            .await
            .map_err(|e| e.to_string())??;
    let standard = settings.standard_workspace(path);
    let (profile, snapshot) = settings_snapshot(settings, path)?;
    Ok((profile, snapshot, standard))
}

struct Native {
    preview_home: Option<PathBuf>,
    rollout_times: BTreeMap<String, i64>,
    owner: OperationalClient,
    catalog: Rpc,
}

impl Native {
    async fn open(
        binary: &Path,
        source: &SourceConfig,
        review: Option<&ChildReview>,
    ) -> Result<Self, String> {
        let owner = OperationalClient::connect(binary, source.clone()).await?;
        owner.validate_server_home(&source.home)?;
        let catalog = Rpc::start(binary, &source.home)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Self {
            owner,
            catalog,
            preview_home: review.is_none().then(|| source.home.clone()),
            rollout_times: review.map(|r| r.rollout_times.clone()).unwrap_or_default(),
        })
    }
    async fn live(&mut self, session: &SessionSummary) -> Result<Value, String> {
        let response = self
            .owner
            .call(
                "thread/read",
                json!({"threadId":session.key.native_id,"includeTurns":false}),
            )
            .await?;
        let thread = &response["thread"];
        identity(thread, session, &self.rollout_times)?;
        Ok(thread.clone())
    }
    async fn saved(&mut self, session: &SessionSummary) -> Result<(Value, bool), String> {
        let id = &session.key.native_id;
        let detail = relocation::read(&mut self.catalog, id).await?;
        identity(&detail, session, &self.rollout_times)?;
        // General archived listings can omit spawn lineage. Query this exact edge,
        // then check the detail and every relationship field returned by the index.
        let (listed, archive) = if let Some(parent) = detail["attachedToThreadId"].as_str() {
            relocation::find_listed(&mut self.catalog, id, &json!({"attachedToThreadId":parent}))
                .await?
                .ok_or("Child missing from the parent's saved side-chat listing.")?
        } else if let Some(parent) = detail["parentThreadId"].as_str() {
            relocation::find_listed(
                &mut self.catalog,
                id,
                &json!({"parentThreadId":parent,"sourceKinds":codex::SOURCE_KINDS}),
            )
            .await?
            .ok_or("Child missing from the parent's saved spawn listing.")?
        } else {
            relocation::listed(&mut self.catalog, id).await?
        };
        identity(&listed, session, &self.rollout_times)?;
        directory(
            &listed,
            Path::new(detail["cwd"].as_str().ok_or("Missing saved directory.")?),
        )?;
        for field in ["attachedToThreadId", "parentThreadId"] {
            if !listed[field].is_null() && listed[field] != detail[field] {
                return Err(format!(
                    "Native {field} disagrees for {id}: listed {}, read {}.",
                    listed[field], detail[field]
                ));
            }
        }
        if let Some(home) = &self.preview_home
            && let Some(time) = relocation_profile::resumed_creation(home, &detail)
        {
            self.rollout_times.insert(id.clone(), time);
        }
        Ok((detail, archive))
    }
    async fn loaded(
        &mut self,
        source: &SourceConfig,
        session: &SessionSummary,
    ) -> Result<bool, String> {
        let id = &session.key.native_id;
        let loaded = self.owner.is_loaded(id).await?;
        if !loaded {
            if !codex::is_thread_id(id) {
                return Err("Malformed Codex session ID.".into());
            }
            let lock = source
                .home
                .join("thread-writer-locks")
                .join(format!("{id}.lock"));
            match fs::OpenOptions::new().read(true).no_follow().open(lock) {
                Ok(file) if file.metadata().is_ok_and(|meta| meta.is_file()) => {
                    // Read-only observation of the native writer lock. Codex acquires its own
                    // exclusive lock when resuming; its ownership check remains authoritative.
                    if fs2::FileExt::try_lock_shared(&file).is_err() {
                        return Err(format!(
                            "Conversation {id} has a writer outside the shared owner."
                        ));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err("Cannot verify the native writer lock.".into()),
            }
        }
        Ok(loaded)
    }
    async fn work(
        &mut self,
        source: &SourceConfig,
        review: &ChildReview,
        path: &Path,
    ) -> Result<(bool, Option<String>, Vec<Terminal>), String> {
        let session = &review.child;
        let id = &session.key.native_id;
        if !self.loaded(source, session).await? {
            return Ok((false, None, vec![]));
        }
        let thread = self.live(session).await?;
        review.lineage(&thread)?;
        environment(&thread, path)?;
        let turn = match RuntimeStatus::from_codex(thread.get("status")) {
            RuntimeStatus::Idle => None,
            status @ (RuntimeStatus::Waiting { .. } | RuntimeStatus::Running) => Some(
                codex_release::active_turn(&mut self.owner, id, status)
                    .await?
                    .id,
            ),
            _ => return Err("Cannot verify the loaded child's current turn.".into()),
        };
        let mut commands = codex_terminals::list(&mut self.owner, id).await?;
        commands.sort_by(|a, b| a.process_id.cmp(&b.process_id));
        Ok((true, turn, commands))
    }
    async fn saved_child(
        &mut self,
        source: &SourceConfig,
        r: &ChildReview,
    ) -> Result<(PathBuf, bool), String> {
        let (thread, archived) = self.saved(&r.child).await?;
        r.lineage(&thread)?;
        let path = PathBuf::from(thread["cwd"].as_str().ok_or("Missing child cwd.")?);
        if path != cwd(&r.child)? && path != r.target {
            return Err("Child moved to another directory.".into());
        }
        let (profile, settings, _) = recorded(source, &thread, &path).await?;
        if r.keep_read_only {
            let (parent, parent_archived) = self.saved(&r.parent).await?;
            directory(&parent, &r.target)?;
            let (parent_profile, parent_settings, _) = recorded(source, &parent, &r.target).await?;
            if archived
                || parent_archived
                || path != r.target
                || parent_profile != Profile::ReadOnly
                || parent_settings["permission"] != read_only_rules()
            {
                return Err(
                    "The parent and side chat must still be read-only at the destination.".into(),
                );
            }
        }
        if !r.matches_saved(&path, profile, settings) {
            return Err(format!(
                "Child {} at {} no longer matches the reviewed model, approval policy or permission grants.",
                r.child.key.native_id,
                path.display()
            ));
        }
        Ok((path, archived))
    }
    async fn parent(
        &mut self,
        source: &SourceConfig,
        r: &ChildReview,
        path: &Path,
    ) -> Result<(bool, bool), String> {
        let (thread, archived) = self.saved(&r.parent).await?;
        directory(&thread, path)?;
        let loaded = self.loaded(source, &r.parent).await?;
        if loaded {
            environment(&self.live(&r.parent).await?, path)?;
        }
        if archived && loaded {
            return Err("Parent is both archived and loaded.".into());
        }
        Ok((loaded, archived))
    }
}

fn read_only_rules() -> Value {
    json!({"type":"managed","network":"restricted","file_system":{"type":"restricted",
        "entries":[{"access":"read","path":{"type":"special","value":{"kind":"root"}}}]}})
}

impl ChildReview {
    // Older builds could persist the untrusted directory default before the
    // Resuming checkpoint was cleared. Construct the only permitted difference
    // from the journal. Never adopt unrelated changes from the current thread.
    fn read_only_recovery(&self, profile: Profile, settings: &Value) -> Option<Self> {
        if !self.attached
            || self.child.archived
            || self.parent.archived
            || self.profile != Profile::Legacy
            || !self.standard_workspace
            || profile != Profile::ReadOnly
        {
            return None;
        }
        let mut revised = self.clone();
        revised.settings["permission"] = read_only_rules();
        revised.settings["activePermissionProfile"] = settings["activePermissionProfile"].clone();
        if revised.settings != *settings {
            return None;
        }
        revised.keep_read_only = true;
        revised.profile = Profile::ReadOnly;
        revised.standard_workspace = false;
        Some(revised)
    }

    pub(crate) fn check_writer(&self, home: &Path) -> Result<(), String> {
        if let Some(writer) = &self.blocker_writer
            && (codex::daemon_pid(home) != Some(writer.pid)
                || crate::providers::codex_standalone::exact_writer(
                    home,
                    &self.child.key.native_id,
                )?
                .as_ref()
                    != Some(writer))
        {
            return Err("Blocking session writer changed. Review the move again.".into());
        }
        Ok(())
    }

    // Codex can assign a built-in name on the first resume of a legacy
    // child. Spawned agents can inherit the name from the relocated parent.
    // Require canonical workspace rules and compare all saved grants again.
    fn resumed_profile(&self, profile: Profile) -> Profile {
        if (self.attached || self.standard_workspace)
            && self.profile == Profile::Legacy
            && profile == Profile::Workspace
            && self.settings["permission"]["file_system"]["entries"]
                .as_array()
                .is_some_and(|entries| {
                    entries.iter().any(|entry| {
                        entry["access"] == "write" && entry["path"]["workspaceRelative"] == ""
                    })
                })
        {
            profile
        } else {
            self.profile
        }
    }

    fn matches_saved(&self, path: &Path, profile: Profile, mut settings: Value) -> bool {
        if profile != self.profile {
            // A spawned agent can inherit the old workspace and the new
            // built-in name together. Still compare the entire grant snapshot.
            let inherited = !self.attached
                && self.standard_workspace
                && self.child.cwd.as_deref() == Some(path);
            if (path != self.target && !inherited) || self.resumed_profile(profile) != profile {
                return false;
            }
            settings["activePermissionProfile"] = Value::Null;
        }
        settings == self.settings
    }

    fn lineage(&self, thread: &Value) -> Result<(), String> {
        if attached(thread, &self.parent.key.native_id)? != self.attached {
            return Err("The kind of child relationship changed.".into());
        }
        Ok(())
    }
    fn permits(&self, turn: &Option<String>, commands: &[Terminal]) -> Result<(), String> {
        if turn.is_some() && turn != &self.turn
            || commands.iter().any(|c| !self.commands.contains(c))
        {
            return Err("The child's active turn or background commands changed. Review the current work again.".into());
        }
        Ok(())
    }
}

pub async fn review(
    binary: &Path,
    source: &SourceConfig,
    child: &SessionSummary,
    parent: &SessionSummary,
    target: &Path,
) -> Result<ChildReview, String> {
    timeout(Duration::from_secs(45), async {
        context(source, child, parent, target)?;
        let mut n = Native::open(binary, source, None).await?;
        let (thread, archive) = n.saved(child).await?;
        let path = cwd(child)?;
        directory(&thread, path)?;
        if archive != child.archived {
            return Err("Child archive state changed.".into());
        }
        let (profile, settings, standard_workspace) = recorded(source, &thread, path).await?;
        let mut r = ChildReview {
            keep_read_only: false,
            rollout_times: BTreeMap::new(),
            blocker_writer: None,
            child: child.clone(),
            parent: parent.clone(),
            target: target.into(),
            loaded: false,
            parent_loaded: false,
            turn: None,
            commands: vec![],
            profile,
            attached: attached(&thread, &parent.key.native_id)?,
            standard_workspace,
            settings,
        };
        let (parent_loaded, parent_archived) = n.parent(source, &r, cwd(parent)?).await?;
        if parent_archived != parent.archived {
            return Err("Parent archive state changed.".into());
        }
        r.parent_loaded = parent_loaded;
        r.rollout_times = n.rollout_times.clone();
        (r.loaded, r.turn, r.commands) = n.work(source, &r, path).await?;
        if r.loaded && archive {
            return Err("Archived child still has a live writer.".into());
        }
        Ok(r)
    })
    .await
    .map_err(|_| "Child review timed out.")?
}

pub async fn recheck(binary: &Path, source: &SourceConfig, r: &ChildReview) -> Result<(), String> {
    let fresh = review(binary, source, &r.child, &r.parent, &r.target).await?;
    r.permits(&fresh.turn, &fresh.commands)?;
    r.check_writer(&source.home)?;
    let mut expected = r.clone();
    expected.blocker_writer = None;
    expected.turn = fresh.turn.clone();
    expected.commands = fresh.commands.clone();
    if fresh != expected {
        return Err(
            "Child or parent ownership, model or permissions changed. Review again.".into(),
        );
    }
    Ok(())
}

/// Renew reviewed work identities. The only settings change eligible for
/// confirmation is an already-relocated, read-only side chat from an older build.
pub async fn refresh_work(
    binary: &Path,
    source: &SourceConfig,
    r: &ChildReview,
    phase: ChildPhase,
) -> Result<(ChildReview, ChildPhase), String> {
    timeout(Duration::from_secs(45), async {
        context(source, &r.child, &r.parent, &r.target)?;
        let mut n = Native::open(binary, source, Some(r)).await?;
        let mut fresh = r.clone();
        if phase == ChildPhase::Resuming && r.attached && r.standard_workspace {
            let (thread, archived) = n.saved(&r.child).await?;
            if !archived && thread["cwd"].as_str() == r.target.to_str() {
                let (profile, settings, _) = recorded(source, &thread, &r.target).await?;
                if let Some(revised) = r.read_only_recovery(profile, &settings) {
                    fresh = revised;
                }
            }
        }
        let (path, archive) = n.saved_child(source, &fresh).await?;
        phase.accepts(&fresh, &path, archive)?;
        let (parent, _) = n.saved(&r.parent).await?;
        let parent_dir = Path::new(parent["cwd"].as_str().ok_or("Missing parent directory.")?);
        if parent_dir != cwd(&r.parent)? && parent_dir != r.target {
            return Err("Parent moved outside the reviewed directories.".into());
        }
        let (parent_loaded, _) = n.parent(source, r, parent_dir).await?;
        let (loaded, turn, commands) = n.work(source, r, &path).await?;
        if archive && loaded {
            return Err("Archived child still has a live writer.".into());
        }
        if fresh.keep_read_only && (turn.is_some() || !commands.is_empty()) {
            return Err("The relocated side chat has new work. Finish it before recovery.".into());
        }
        // A spawned agent can inherit the parent's old turn workspace. A side
        // chat can also reopen at its original path before resume commits.
        // Only a fresh review can restart an idle child at that path.
        let phase = if phase == ChildPhase::Resuming
            && !r.child.archived
            && loaded
            && path != r.target
            && parent_dir == r.target
        {
            if turn.is_some() || !commands.is_empty() {
                return Err("The resumed child has new work. Finish it before recovery.".into());
            }
            ChildPhase::Reviewed
        } else {
            phase
        };
        if matches!(
            phase,
            ChildPhase::Reviewed | ChildPhase::LoadingParent | ChildPhase::Resuming
        ) {
            fresh.loaded = loaded;
            fresh.parent_loaded = parent_loaded;
        }
        fresh.turn = turn;
        fresh.commands = commands;
        Ok((fresh, phase))
    })
    .await
    .map_err(|_| "Child recovery review timed out.")?
}

impl ChildPhase {
    fn accepts(self, r: &ChildReview, path: &Path, archive: bool) -> Result<(), String> {
        let old = path == cwd(&r.child)?;
        let target = path == r.target;
        let valid = match self {
            Self::Reviewed | Self::LoadingParent | Self::Stopping => {
                old && archive == r.child.archived
            }
            Self::Archiving => old && !r.child.archived,
            Self::Unarchiving => old,
            Self::Resuming => (old || target) && !archive,
            Self::Verified => target && !archive,
            Self::RestoringArchive => target && r.child.archived,
            Self::Complete => target && archive == r.child.archived,
        };
        if !valid {
            return Err(
                "The child's directory or archive state conflicts with the journal.".into(),
            );
        }
        Ok(())
    }
}

impl Native {
    async fn ensure_parent(
        &mut self,
        source: &SourceConfig,
        r: &ChildReview,
        phase: ChildPhase,
        checkpoint: &mut impl FnMut(ChildPhase) -> Result<(), String>,
    ) -> Result<(), String> {
        let (thread, archived) = self.saved(&r.parent).await?;
        directory(&thread, &r.target)?;
        if archived {
            return Err("Restore the reviewed parent before relinking its child.".into());
        }
        self.loaded(source, &r.parent).await?;
        checkpoint(if phase == ChildPhase::Reviewed {
            ChildPhase::LoadingParent
        } else {
            phase
        })?;
        // Subscribe even when already loaded, to keep this exact parent resident
        // throughout the child's archive and resume. No setting override or turn.
        let response = self
            .owner
            .call(
                "thread/resume",
                json!({"threadId":r.parent.key.native_id,"excludeTurns":true}),
            )
            .await?;
        identity(&response["thread"], &r.parent, &self.rollout_times)?;
        environment(&response["thread"], &r.target)?;
        if response["cwd"].as_str() != r.target.to_str()
            || response["runtimeWorkspaceRoots"] != json!([r.target])
            || !self.owner.is_loaded(&r.parent.key.native_id).await?
        {
            return Err("The parent is not loaded at the verified destination.".into());
        }
        Ok(())
    }

    async fn stop(
        &mut self,
        source: &SourceConfig,
        r: &ChildReview,
        path: &Path,
        phase: ChildPhase,
        checkpoint: &mut impl FnMut(ChildPhase) -> Result<(), String>,
    ) -> Result<(), String> {
        let id = &r.child.key.native_id;
        let (_, turn, commands) = self.work(source, r, path).await?;
        r.permits(&turn, &commands)?;
        if let Some(turn) = turn {
            checkpoint(phase)?;
            r.check_writer(&source.home)?;
            self.owner
                .call("turn/interrupt", json!({"threadId":id,"turnId":turn}))
                .await?;
            for _ in 0..80 {
                let (_, current, commands) = self.work(source, r, path).await?;
                r.permits(&current, &commands)?;
                if current.is_none() {
                    break;
                }
                sleep(Duration::from_millis(100)).await;
            }
        }
        for command in &r.commands {
            let (_, turn, commands) = self.work(source, r, path).await?;
            if turn.is_some() {
                return Err("The child is still active. Review the remaining work.".into());
            }
            r.permits(&turn, &commands)?;
            if commands.contains(command) {
                checkpoint(phase)?;
                r.check_writer(&source.home)?;
                codex_terminals::stop_one_reviewed(&mut self.owner, id, command, &r.commands)
                    .await
                    .map_err(|b| b.failure().detail)?;
            }
        }
        let (_, turn, commands) = self.work(source, r, path).await?;
        if turn.is_some() || !commands.is_empty() {
            return Err("Child still has work. Review the current turn and commands.".into());
        }
        Ok(())
    }

    async fn archived_unloaded(
        &mut self,
        source: &SourceConfig,
        r: &ChildReview,
        path: &Path,
    ) -> Result<(), String> {
        let mut last_error = "Codex did not confirm archive and unload of the child.".to_owned();
        for _ in 0..40 {
            match self.saved_child(source, r).await {
                Ok((saved, _)) if saved != path => {
                    return Err("Child moved during temporary archive.".into());
                }
                Ok((_, true)) if !self.loaded(source, &r.child).await? => return Ok(()),
                Ok(_) => {}
                Err(error) => last_error = error,
            }
            sleep(Duration::from_millis(100)).await;
        }
        Err(last_error)
    }

    async fn verify_child(
        &mut self,
        source: &SourceConfig,
        r: &ChildReview,
        archive: bool,
    ) -> Result<(), String> {
        let (path, archived) = self.saved_child(source, r).await?;
        if path != r.target || archive != archived {
            return Err("Child destination or final archive state could not be verified.".into());
        }
        if self.loaded(source, &r.child).await? {
            if archive {
                return Err("Archived child still has a writer.".into());
            }
            let thread = self.live(&r.child).await?;
            r.lineage(&thread)?;
            environment(&thread, &r.target)?;
        }
        Ok(())
    }
}

fn resume_settings(response: &Value, r: &ChildReview) -> Result<(), String> {
    identity(&response["thread"], &r.child, &r.rollout_times)?;
    r.lineage(&response["thread"])?;
    environment(&response["thread"], &r.target)?;
    directory(response, &r.target)?;
    // Compare the parsed profile once. Native responses can include
    // extends: null where the saved record omits the field.
    let profile = Profile::from_native(&response["activePermissionProfile"])?;
    relocation::simple_permissions(response, &r.target, r.resumed_profile(profile))
        .map_err(|e| e.to_string())?;
    for field in [
        "model",
        "modelProvider",
        "approvalPolicy",
        "approvalsReviewer",
    ] {
        if response[field] != r.settings[field] {
            return Err(format!("The child's native {field} changed during resume."));
        }
    }
    Ok(())
}

pub async fn execute(
    binary: &Path,
    source: &SourceConfig,
    r: &ChildReview,
    phase: ChildPhase,
    mut checkpoint: impl FnMut(ChildPhase) -> Result<(), String>,
) -> Result<(), String> {
    timeout(Duration::from_secs(90), async {
        context(source, &r.child, &r.parent, &r.target)?;
        let mut n = Native::open(binary, source, Some(r)).await?;
        if r.keep_read_only {
            if !matches!(
                phase,
                ChildPhase::Resuming | ChildPhase::Verified | ChildPhase::Complete
            ) {
                return Err("Unexpected checkpoint for read-only recovery.".into());
            }
            n.verify_child(source, r, false).await?;
            return checkpoint(ChildPhase::Verified);
        }
        let (path, mut archived) = n.saved_child(source, r).await?;
        phase.accepts(r, &path, archived)?;
        if matches!(
            phase,
            ChildPhase::Verified | ChildPhase::RestoringArchive | ChildPhase::Complete
        ) {
            return n.verify_child(source, r, archived).await;
        }
        let id = &r.child.key.native_id;
        let loaded = n.loaded(source, &r.child).await?;
        if matches!(phase, ChildPhase::Reviewed | ChildPhase::LoadingParent) && loaded != r.loaded {
            return Err("Child ownership changed after confirmation.".into());
        }
        if archived && loaded {
            return Err("Archived child still has a live writer.".into());
        }
        // The resume can commit before its acknowledgement. Verify the saved
        // result in place. A nested parent may already have unloaded and cannot
        // be resumed directly without its own parent.
        if phase == ChildPhase::Resuming && path == r.target && !archived {
            n.parent(source, r, &r.target).await?;
            if loaded {
                let response = n
                    .owner
                    .call(
                        "thread/resume",
                        json!({"threadId": id, "excludeTurns": true}),
                    )
                    .await?;
                resume_settings(&response, r)?;
            }
            n.verify_child(source, r, false).await?;
            return checkpoint(ChildPhase::Verified);
        }
        if phase == ChildPhase::Reviewed && path == r.target && !archived {
            n.verify_child(source, r, false).await?;
            return checkpoint(ChildPhase::Verified);
        }
        if matches!(
            phase,
            ChildPhase::Reviewed
                | ChildPhase::LoadingParent
                | ChildPhase::Stopping
                | ChildPhase::Archiving
        ) {
            let (_, turn, commands) = n.work(source, r, &path).await?;
            r.permits(&turn, &commands)?;
        }
        n.ensure_parent(source, r, phase, &mut checkpoint).await?;
        if !matches!(phase, ChildPhase::Resuming | ChildPhase::Unarchiving) && loaded {
            let stop_phase = if phase == ChildPhase::Archiving {
                phase
            } else {
                ChildPhase::Stopping
            };
            n.stop(source, r, &path, stop_phase, &mut checkpoint)
                .await?;
            let (latest, archive) = n.saved_child(source, r).await?;
            if latest != path || archive != archived {
                return Err("Child changed after stopping reviewed work.".into());
            }
            let (still_loaded, turn, commands) = n.work(source, r, &path).await?;
            if turn.is_some() || !commands.is_empty() {
                return Err("New work appeared before child archive.".into());
            }
            if still_loaded {
                checkpoint(ChildPhase::Archiving)?;
                r.check_writer(&source.home)?;
                n.owner
                    .call("thread/archive", json!({"threadId":id}))
                    .await?;
                n.archived_unloaded(source, r, &path).await?;
                archived = true;
            }
        }
        if archived {
            n.archived_unloaded(source, r, &path).await?;
            checkpoint(ChildPhase::Unarchiving)?;
            n.owner
                .call("thread/unarchive", json!({"threadId":id}))
                .await?;
            let (after, archive) = n.saved_child(source, r).await?;
            if archive || after != path {
                return Err("Child unarchive could not be verified.".into());
            }
        }
        if n.loaded(source, &r.child).await? {
            return Err("Another client loaded the child before resume.".into());
        }
        if n.parent(source, r, &r.target).await? != (true, false) {
            return Err("Parent unloaded before child resume.".into());
        }
        checkpoint(ChildPhase::Resuming)?;
        let mut params = json!({"threadId":id,"excludeTurns":true});
        // Attached-only side chats retain their own workspace. Spawned agents
        // inherit the parent's workspace and reject explicit directory overrides.
        if r.attached {
            if r.standard_workspace && r.profile == Profile::Legacy {
                params["permissions"] = json!(":workspace");
            }
            params["cwd"] = json!(r.target);
            params["runtimeWorkspaceRoots"] = json!([r.target]);
        }
        let response = n.owner.call("thread/resume", params).await?;
        resume_settings(&response, r)?;
        for _ in 0..40 {
            if n.verify_child(source, r, false).await.is_ok() {
                checkpoint(ChildPhase::Verified)?;
                return Ok(());
            }
            sleep(Duration::from_millis(100)).await;
        }
        n.verify_child(source, r, false).await?;
        checkpoint(ChildPhase::Verified)
    })
    .await
    .map_err(|_| "Child relocation timed out. Recover from the recorded step.")?
}

/// Called in reverse dependency order after the child and its descendants have
/// been verified. Retry reconciles an archive whose acknowledgement was lost.
pub async fn restore_archive(
    binary: &Path,
    source: &SourceConfig,
    r: &ChildReview,
    phase: ChildPhase,
    mut checkpoint: impl FnMut(ChildPhase) -> Result<(), String>,
) -> Result<(), String> {
    timeout(Duration::from_secs(60), async {
        context(source, &r.child, &r.parent, &r.target)?;
        if !matches!(
            phase,
            ChildPhase::Verified | ChildPhase::RestoringArchive | ChildPhase::Complete
        ) {
            return Err("Child has not been verified at its destination.".into());
        }
        let mut n = Native::open(binary, source, Some(r)).await?;
        let (path, archived) = n.saved_child(source, r).await?;
        phase.accepts(r, &path, archived)?;
        if r.child.archived && !archived {
            n.stop(
                source,
                r,
                &path,
                ChildPhase::RestoringArchive,
                &mut checkpoint,
            )
            .await?;
            n.verify_child(source, r, false).await?;
            let (_, turn, commands) = n.work(source, r, &path).await?;
            if turn.is_some() || !commands.is_empty() {
                return Err("New child work appeared before archive restoration.".into());
            }
            checkpoint(ChildPhase::RestoringArchive)?;
            n.owner
                .call("thread/archive", json!({"threadId":r.child.key.native_id}))
                .await?;
            n.archived_unloaded(source, r, &path).await?;
        }
        n.verify_child(source, r, r.child.archived).await?;
        checkpoint(ChildPhase::Complete)
    })
    .await
    .map_err(|_| "Child archive restoration timed out. Recover from the recorded step.")?
}

pub async fn verify(
    binary: &Path,
    source: &SourceConfig,
    r: &ChildReview,
    expected_archived: bool,
) -> Result<(), String> {
    timeout(Duration::from_secs(30), async {
        context(source, &r.child, &r.parent, &r.target)?;
        let mut n = Native::open(binary, source, Some(r)).await?;
        n.verify_child(source, r, expected_archived).await
    })
    .await
    .map_err(|_| "Child verification timed out.")?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> ChildReview {
        let session = |id, folder| {
            serde_json::from_value(json!({
                "key":{"provider":"codex","source_id":"test","native_id":id},
                "title":id,"cwd":folder,"created_at":1,"updated_at":1
            }))
            .unwrap()
        };
        ChildReview {
            keep_read_only: false,
            rollout_times: BTreeMap::new(),
            blocker_writer: None,
            child: session("child", "/old"),
            parent: session("parent", "/new"),
            target: "/new".into(),
            loaded: true,
            parent_loaded: true,
            turn: Some("turn-1".into()),
            commands: vec![Terminal {
                process_id: "1".into(),
                item_id: "item-1".into(),
                command: "watch".into(),
                cwd: "/old".into(),
            }],
            profile: Profile::Legacy,
            attached: false,
            standard_workspace: false,
            settings: Value::Null,
        }
    }
    #[test]
    fn interrupted_side_recovery_only_accepts_the_read_only_default() {
        let mut review = plan();
        review.attached = true;
        review.standard_workspace = true;
        review.settings = json!({"model":"original","approvalPolicy":"on-request",
            "permission":{},"activePermissionProfile":null});
        let saved = json!({"model":"original","approvalPolicy":"on-request",
            "permission":read_only_rules(),"activePermissionProfile":{"id":":read-only"}});
        let approved = review
            .read_only_recovery(Profile::ReadOnly, &saved)
            .unwrap();
        assert!(approved.keep_read_only);
        assert_eq!(approved.settings, saved);
        for field in [
            "model",
            "approvalPolicy",
            "modelProvider",
            "approvalsReviewer",
        ] {
            let mut other = saved.clone();
            other[field] = json!("changed");
            assert!(
                review
                    .read_only_recovery(Profile::ReadOnly, &other)
                    .is_none()
            );
        }
        let mut other = saved.clone();
        other["permission"]["network"] = json!("enabled");
        assert!(
            review
                .read_only_recovery(Profile::ReadOnly, &other)
                .is_none()
        );
        review.standard_workspace = false;
        assert!(
            review
                .read_only_recovery(Profile::ReadOnly, &saved)
                .is_none()
        );
        review.standard_workspace = true;
        review.attached = false;
        assert!(
            review
                .read_only_recovery(Profile::ReadOnly, &saved)
                .is_none()
        );
    }

    #[test]
    fn town_outskirts_interrupted_spawn_at_source() {
        let mut r = plan();
        r.attached = false;
        r.standard_workspace = true;
        r.settings = json!({"activePermissionProfile":null,"permission":{"network":"restricted","file_system":{"entries":[{"access":"write","path":{"workspaceRelative":""}}]}}});
        let mut saved = r.settings.clone();
        saved["activePermissionProfile"] = json!({"id":":workspace"});
        assert!(r.matches_saved(Path::new("/old"), Profile::Workspace, saved.clone()));
        assert!(!r.matches_saved(Path::new("/other"), Profile::Workspace, saved.clone()));
        saved["permission"]["network"] = json!("enabled");
        assert!(!r.matches_saved(Path::new("/old"), Profile::Workspace, saved));
    }

    #[test]
    fn attached_resume_accepts_a_builtin_name_only_with_unchanged_saved_grants() {
        let mut review = plan();
        review.attached = true;
        review.settings = json!({"activePermissionProfile":null,"permission":{"network":"restricted","file_system":{"entries":[{"access":"write","path":{"workspaceRelative":""}}]}}});
        let mut saved = review.settings.clone();
        saved["activePermissionProfile"] = json!({"id":":workspace"});
        assert!(review.matches_saved(&review.target, Profile::Workspace, saved.clone()));
        assert!(!review.matches_saved(Path::new("/old"), Profile::Workspace, saved.clone()));
        let mut changed = saved.clone();
        changed["permission"]["network"] = json!("enabled");
        assert!(!review.matches_saved(&review.target, Profile::Workspace, changed));
        review.attached = false;
        assert!(!review.matches_saved(&review.target, Profile::Workspace, saved.clone()));
        review.standard_workspace = true;
        assert!(review.matches_saved(&review.target, Profile::Workspace, saved.clone()));
        let mut changed = saved.clone();
        changed["permission"]["file_system"]["entries"][0]["access"] = json!("read");
        assert!(!review.matches_saved(&review.target, Profile::Workspace, changed));
        review.attached = true;
        review.profile = Profile::Workspace;
        review.settings = saved;
        let mut response = json!({
            "thread":{"id":"child","createdAt":1,"attachedToThreadId":"parent","cwd":"/new",
                      "environments":[{"environmentId":"local","cwd":"/new","runtimeWorkspaceRoots":["/new"]}]},
            "cwd":"/new","runtimeWorkspaceRoots":["/new"],
            "activePermissionProfile":{"id":":workspace","extends":null},
            "sandbox":{"type":"workspaceWrite","networkAccess":false,"excludeTmpdirEnvVar":false,
                       "excludeSlashTmp":false,"writableRoots":[]}
        });
        resume_settings(&response, &review).unwrap();
        response["activePermissionProfile"]["extends"] = json!("custom");
        assert!(resume_settings(&response, &review).is_err());
    }

    #[test]
    fn recovery_allows_only_reviewed_work_even_when_process_ids_match() {
        let review = plan();
        assert!(review.permits(&None, &[]).is_ok());
        assert!(review.permits(&review.turn, &review.commands).is_ok());
        assert!(review.permits(&Some("new-turn".into()), &[]).is_err());
        let mut changed = review.commands.clone();
        changed[0].item_id = "replacement".into();
        assert!(review.permits(&None, &changed).is_err());
    }

    #[test]
    fn journal_reconciles_lost_archive_unarchive_resume_and_rearchive_acknowledgements() {
        let mut r = plan();
        let old = Path::new("/old");
        let target = Path::new("/new");
        assert!(ChildPhase::Reviewed.accepts(&r, old, true).is_err());
        for archive in [true, false] {
            assert!(ChildPhase::Archiving.accepts(&r, old, archive).is_ok());
            assert!(ChildPhase::Unarchiving.accepts(&r, old, archive).is_ok());
            assert!(ChildPhase::Archiving.accepts(&r, target, archive).is_err());
        }
        for path in [old, target] {
            assert!(ChildPhase::Resuming.accepts(&r, path, false).is_ok());
        }
        assert!(ChildPhase::Resuming.accepts(&r, old, true).is_err());
        r.child.archived = true;
        for archive in [true, false] {
            assert!(
                ChildPhase::RestoringArchive
                    .accepts(&r, target, archive)
                    .is_ok()
            );
        }
        assert!(ChildPhase::Complete.accepts(&r, target, false).is_err());
    }

    #[test]
    fn lineage_rejects_ambiguous_or_changed_parents() {
        assert_eq!(attached(&json!({"attachedToThreadId":"p"}), "p"), Ok(true));
        assert_eq!(
            attached(&json!({"parentThreadId":"p","forkedFromId":"p"}), "p"),
            Ok(false)
        );
        assert_eq!(
            attached(&json!({"parentThreadId":"p","attachedToThreadId":"p"}), "p"),
            Ok(false)
        );
        assert!(
            attached(
                &json!({"parentThreadId":"other","attachedToThreadId":"p"}),
                "p"
            )
            .is_err()
        );
        assert!(attached(&json!({"forkedFromId":"p"}), "p").is_err());
    }

    #[test]
    fn permission_comparison_rebases_workspace_rules_and_rejects_other_writable_roots() {
        let settings = |path: &str, root: &str| {
            serde_json::from_value(json!({
            "model":"test","model_provider_id":"local","approval_policy":"never","approvals_reviewer":"user",
            "cwd":path,"runtime_workspace_roots":[path],
            "permission_profile":{"type":"managed","network":"restricted","file_system":{"type":"restricted","entries":[
                {"path":{"type":"path","path":root},"access":"write"}
            ]}}
        })).unwrap()
        };
        assert_eq!(
            settings_snapshot(settings("/old", "/old"), Path::new("/old")).unwrap(),
            settings_snapshot(settings("/new", "/new"), Path::new("/new")).unwrap()
        );
        assert!(settings_snapshot(settings("/old", "/other"), Path::new("/old")).is_err());
    }
}
