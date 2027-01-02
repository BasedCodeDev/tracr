//! Provider-independent browser state and generation-scoped discovery.
use crate::{
    config::SourceConfig,
    domain::*,
    providers::{SessionProvider, codex::CodexProvider, fixture::FixtureProvider},
    shared::{Channel, Role},
    startup_trace::Trace,
};
use serde::Serialize;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{Semaphore, mpsc},
    task::JoinHandle,
};

#[derive(Clone)]
pub enum SourceSpec {
    Codex {
        binary: PathBuf,
        source: SourceConfig,
    },
    Fixture(PathBuf),
}
impl SourceSpec {
    /// A configured source that can launch a fresh session.
    pub fn creation_source_id(&self) -> Option<&SourceId> {
        match self {
            Self::Codex { source, .. } => Some(&source.id),
            Self::Fixture(_) => None,
        }
    }

    pub fn prepare_new(&self, cwd: &std::path::Path) -> Result<LaunchCommand, String> {
        match self {
            Self::Codex { binary, source } => {
                crate::providers::codex::prepare_new(binary, source, cwd).map_err(|e| e.to_string())
            }
            Self::Fixture(_) => Err("Fixture data is browse-only.".into()),
        }
    }
    pub async fn prepare_interactive_new(
        &self,
        cwd: &std::path::Path,
    ) -> Result<LaunchCommand, String> {
        let mut launch = self.prepare_new(cwd)?;
        if let Self::Codex { source, .. } = self {
            crate::providers::codex::ensure_worktree_daemon(&mut launch, &source.home).await?;
        }
        Ok(launch)
    }
    pub fn label(&self) -> String {
        match self {
            Self::Codex { source, .. } => source.home.display().to_string(),
            Self::Fixture(path) => path.display().to_string(),
        }
    }
    pub(crate) async fn open(&self) -> Result<Provider, String> {
        self.open_with_trace(Trace::default()).await
    }
    async fn open_with_trace(&self, trace: Trace) -> Result<Provider, String> {
        match self {
            Self::Codex { binary, source } => {
                CodexProvider::connect_with_trace(binary, source.clone(), trace)
                    .await
                    .map(|provider| Provider::Codex(Box::new(provider)))
                    .map_err(|e| e.to_string())
            }
            Self::Fixture(path) => FixtureProvider::open(path)
                .map(Provider::Fixture)
                .map_err(|e| e.to_string()),
        }
    }
}
pub enum Provider {
    Codex(Box<CodexProvider>),
    Fixture(FixtureProvider),
}
impl Provider {
    pub(crate) async fn capture_session(
        &self,
        key: &SessionKey,
    ) -> Result<Option<(SessionSummary, Option<PathBuf>)>, String> {
        match self {
            Self::Codex(provider) => provider
                .capture_session(key)
                .await
                .map_err(|e| e.to_string()),
            Self::Fixture(_) => Ok(None),
        }
    }

    pub async fn visible_history(
        &self,
        key: &SessionKey,
    ) -> Result<Vec<crate::transcript::VisibleHistoryTurn>, String> {
        match self {
            Self::Codex(provider) => provider
                .visible_history(key)
                .await
                .map_err(|e| e.to_string()),
            Self::Fixture(_) => Err("Fixture data does not contain session history.".into()),
        }
    }

    pub(crate) async fn search_content(
        &self,
        key: &SessionKey,
    ) -> Result<Vec<crate::search::Content>, String> {
        match self {
            Self::Codex(p) => p.search_content(key).await,
            Self::Fixture(p) => p.search_content(key).await,
        }
        .map_err(|e| e.to_string())
    }
    pub async fn prepare_resume(&self, session: &SessionSummary) -> Result<ResumeCommand, String> {
        match self {
            Self::Codex(p) => p.prepare_interactive_resume(session).await,
            Self::Fixture(p) => p.prepare_resume(session).await,
        }
        .map_err(|e| e.to_string())
    }

    async fn page(
        &self,
        cursor: Option<crate::providers::Cursor>,
    ) -> Result<crate::providers::SessionPage, String> {
        match self {
            Self::Codex(p) => p.list(cursor).await,
            Self::Fixture(p) => p.list(cursor).await,
        }
        .map_err(|e| e.to_string())
    }
    pub(crate) async fn read(&self, key: &SessionKey) -> Result<Option<SessionSummary>, String> {
        match self {
            Self::Codex(p) => p.read(key).await,
            Self::Fixture(p) => p.read(key).await,
        }
        .map_err(|e| e.to_string())
    }
    pub(crate) async fn close(&self) {
        if let Self::Codex(p) = self {
            p.close().await;
        }
    }
}

/// A pending input request identified by verified Codex rollout history.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NativeWaiting {
    pub call_id: String,
    /// CLOCK_MONOTONIC nanoseconds at the first poll that saw this call.
    pub first_observed_ns: Option<u64>,
}

pub enum Update {
    Live {
        generation: u64,
        source: usize,
        poll_started: Instant,
        statuses: BTreeMap<SessionKey, RuntimeStatus>,
        folders: BTreeMap<SessionKey, PathBuf>,
        sessions: BTreeMap<SessionKey, SessionSummary>,
        unsaved: BTreeMap<SessionKey, SessionSummary>,
        titles: BTreeMap<SessionKey, String>,
        error: Option<String>,
    },
    StandaloneLive {
        generation: u64,
        source: usize,
        poll_started: Instant,
        threads: BTreeMap<SessionKey, (RuntimeStatus, Option<SessionSummary>)>,
        waiting: BTreeMap<SessionKey, NativeWaiting>,
    },
    Ready {
        generation: u64,
        source: usize,
        provider: Arc<Provider>,
    },
    Page {
        generation: u64,
        source: usize,
        sessions: Vec<SessionSummary>,
        warnings: Vec<String>,
    },
    Finished {
        generation: u64,
        source: usize,
        error: Option<String>,
    },
    Folder {
        generation: u64,
        path: PathBuf,
        status: FolderStatus,
    },
    Detail {
        generation: u64,
        key: SessionKey,
        value: Box<Result<Option<SessionSummary>, String>>,
    },
}
impl Update {
    fn generation(&self) -> u64 {
        match self {
            Self::Live { generation, .. }
            | Self::StandaloneLive { generation, .. }
            | Self::Ready { generation, .. }
            | Self::Page { generation, .. }
            | Self::Finished { generation, .. }
            | Self::Folder { generation, .. }
            | Self::Detail { generation, .. } => *generation,
        }
    }
    pub(crate) fn trace_details(&self) -> (&'static str, Option<usize>, Option<usize>) {
        match self {
            Self::Ready { source, .. } => ("ui_apply_ready", Some(*source), None),
            Self::Page {
                source, sessions, ..
            } => ("ui_apply_page", Some(*source), Some(sessions.len())),
            Self::Finished { source, .. } => ("ui_apply_finished", Some(*source), None),
            Self::Live {
                source, statuses, ..
            } => ("ui_apply_live", Some(*source), Some(statuses.len())),
            Self::StandaloneLive {
                source, threads, ..
            } => (
                "ui_apply_standalone_live",
                Some(*source),
                Some(threads.len()),
            ),
            Self::Folder { .. } => ("ui_apply_folder", None, None),
            Self::Detail { .. } => ("ui_apply_detail", None, None),
        }
    }
}

#[derive(Default)]
pub struct SourceState {
    pub live: BTreeMap<SessionKey, RuntimeStatus>,
    pub live_error: Option<String>,
    pub live_checked: bool,
    live_folders: BTreeMap<SessionKey, PathBuf>,
    live_sessions: BTreeMap<SessionKey, SessionSummary>,
    unsaved_live_sessions: BTreeMap<SessionKey, SessionSummary>,
    standalone: BTreeMap<SessionKey, (RuntimeStatus, Option<SessionSummary>)>,
    standalone_waiting: BTreeMap<SessionKey, NativeWaiting>,
    live_titles: BTreeMap<SessionKey, String>,
    committed: BTreeMap<SessionKey, SessionSummary>,
    staging: BTreeMap<SessionKey, SessionSummary>,
    pub loading: bool,
    pub error: Option<String>,
    pub warnings: Vec<String>,
    pub provider: Option<Arc<Provider>>,
}
impl SourceState {
    fn summary(&self, key: &SessionKey) -> Option<&SessionSummary> {
        self.staging
            .get(key)
            .or_else(|| self.committed.get(key))
            .or_else(|| self.live_sessions.get(key))
            .or_else(|| self.standalone.get(key)?.1.as_ref())
    }

    fn display_summary(&self, session: &SessionSummary) -> SessionSummary {
        let mut row = session.clone();
        if let Some(title) = self.live_titles.get(&row.key) {
            row.title.clone_from(title);
        }
        // The saved overview can lack the attachment returned by thread/read.
        if row.attached_to_thread_id.is_none() {
            row.attached_to_thread_id = self.live_attachment(&row.key).map(str::to_owned);
        }
        row
    }

    fn live_attachment(&self, key: &SessionKey) -> Option<&str> {
        self.live_sessions
            .get(key)
            .into_iter()
            .chain(self.unsaved_live_sessions.get(key))
            .chain(
                self.standalone
                    .get(key)
                    .and_then(|(_, summary)| summary.as_ref()),
            )
            .find_map(|live| live.attached_to_thread_id.as_deref())
    }

    pub(crate) fn contains(&self, key: &SessionKey) -> bool {
        self.summary(key).is_some()
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FolderFilter {
    All,
    Unlinked,
    Unknown,
    Path(PathBuf),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectResult {
    pub name: String,
    pub root: PathBuf,
}

impl ProjectResult {
    pub(crate) fn matches_filter(&self, lowercase_query: &str) -> bool {
        self.name.to_lowercase().contains(lowercase_query)
            || self.root.file_name().is_some_and(|alias| {
                alias
                    .to_string_lossy()
                    .to_lowercase()
                    .contains(lowercase_query)
            })
    }
}

#[derive(Clone, Debug)]
pub struct FolderCheckout {
    pub repository: PathBuf,
    pub linked: bool,
    pub status: Option<crate::git::BranchStatus>,
}

#[derive(Clone, Debug)]
pub struct FolderRow {
    pub checkout: Option<FolderCheckout>,
    pub has_children: bool,
    pub filter: FolderFilter,
    pub label: String,
    pub depth: usize,
    pub count: usize,
    pub status_counts: FolderStatusCounts,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderStatusCounts {
    pub reviewing: usize,
    pub finished: usize,
    pub running: usize,
    pub idle: usize,
    pub waiting: usize,
    pub unloaded: usize,
    pub unknown: usize,
    pub error: usize,
}

impl FolderStatusCounts {
    fn record(&mut self, status: crate::domain::DisplayStatus) {
        let count = match status.runtime {
            _ if status.reviewing => &mut self.reviewing,
            _ if status.finished => &mut self.finished,
            RuntimeStatus::Running => &mut self.running,
            RuntimeStatus::Idle => &mut self.idle,
            RuntimeStatus::Waiting { .. } => &mut self.waiting,
            RuntimeStatus::Unloaded => &mut self.unloaded,
            RuntimeStatus::Unknown => &mut self.unknown,
            RuntimeStatus::Error => &mut self.error,
        };
        *count += 1;
    }

    fn add(&mut self, other: &Self) {
        self.reviewing += other.reviewing;
        self.finished += other.finished;
        self.running += other.running;
        self.idle += other.idle;
        self.waiting += other.waiting;
        self.unloaded += other.unloaded;
        self.unknown += other.unknown;
        self.error += other.error;
    }

    fn total(&self) -> usize {
        self.finished
            + self.reviewing
            + self.running
            + self.idle
            + self.waiting
            + self.unloaded
            + self.unknown
            + self.error
    }
}
#[derive(Serialize)]
pub struct SourceDiagnostic {
    pub source: String,
    pub complete: bool,
    pub error: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HostedSession {
    pub folder: PathBuf,
    pub title: String,
    pub status: Option<RuntimeStatus>,
}

#[derive(Default)]
struct BrowserCache {
    catalog: Option<Arc<Vec<SessionSummary>>>,
    visible: Option<(SessionScope, Arc<Vec<SessionSummary>>)>,
    folders: Option<(FolderScope, Arc<Vec<FolderRow>>)>,
    projects: Option<(bool, Arc<Vec<ProjectResult>>)>,
}

#[derive(PartialEq, Eq)]
struct SessionScope {
    folder: FolderFilter,
    focus: Option<PathBuf>,
    query: String,
    archived: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct FolderScope {
    initial: Option<PathBuf>,
    focus: Option<PathBuf>,
    expanded: BTreeSet<PathBuf>,
    archived: bool,
}

/// Linked checkouts replace their physical parent with their owning project.
#[derive(Default)]
struct FolderParents(BTreeMap<PathBuf, PathBuf>);

impl FolderParents {
    fn parent<'a>(&'a self, path: &'a Path) -> Option<&'a Path> {
        self.0
            .get(path)
            .map(PathBuf::as_path)
            .or_else(|| path.parent())
    }

    fn ancestors<'a>(&'a self, path: &'a Path) -> impl Iterator<Item = &'a Path> {
        std::iter::successors(Some(path), |path| self.parent(path))
    }

    fn from_inventory(repositories: &BTreeMap<PathBuf, crate::git::Repository>) -> Self {
        let mut parents = Self::default();
        for repo in repositories.values() {
            let Some((main, linked)) = repo.worktrees.split_first() else {
                continue;
            };
            for worktree in linked {
                // Two repositories may each have a checkout enclosing the other's
                // project. Keep the physical parent when projection would form a loop.
                if !parents.ancestors(&main.path).any(|p| p == worktree.path) {
                    parents.0.insert(worktree.path.clone(), main.path.clone());
                }
            }
        }
        parents
    }
}

pub struct Browser {
    pub(crate) reviewing: BTreeSet<SessionKey>,
    pub(crate) unseen_completions: BTreeMap<SessionKey, i64>,
    pub(crate) input_times: BTreeMap<SessionKey, i64>,
    cache: Option<RefCell<BrowserCache>>,
    pub(crate) view_revision: u64,
    pub deep_search: bool,
    pub search_cache: BTreeMap<SessionKey, crate::search::CachedContent>,
    pub ownership: BTreeMap<PathBuf, crate::git_discovery::Ownership>,
    project_roots: RefCell<BTreeMap<PathBuf, Option<PathBuf>>>,
    pub git_generation: u64,
    retired_repositories: BTreeSet<PathBuf>,
    repository_candidates: BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    pub repository_errors: BTreeMap<PathBuf, String>,
    pub repositories: BTreeMap<PathBuf, crate::git::Repository>,
    folder_parents: FolderParents,
    worktree_order: BTreeMap<PathBuf, (u64, BTreeMap<String, usize>)>,
    pub worktree_status: BTreeMap<PathBuf, crate::worktree_status::Status>,
    pub(crate) worktree_status_revisions: BTreeMap<PathBuf, u64>,
    pub(crate) clean_worktree_heads: BTreeMap<PathBuf, String>,
    remembered_sessions: BTreeMap<PathBuf, SessionKey>,
    pub state_path: Option<PathBuf>,
    pub launch_folder: Option<PathBuf>,
    /// Explicit initial workspace path, before applying saved browser focus.
    pub requested_workspace: Option<PathBuf>,
    pub state_warning: Option<String>,
    pub generation: u64,
    pub sources: Vec<SourceState>,
    pub specs: Vec<SourceSpec>,
    pub folders: BTreeMap<PathBuf, FolderStatus>,
    terminal_folders: BTreeSet<PathBuf>,
    hosted_sessions: BTreeMap<SessionKey, HostedSession>,
    pub folder: FolderFilter,
    pub initial_folder: Option<PathBuf>,
    pub focus_root: Option<PathBuf>,
    pub focus_notice: Option<String>,
    pub expanded: BTreeSet<PathBuf>,
    pub(crate) subagent_groups: BTreeMap<SessionKey, bool>,
    pub query: String,
    pub include_archived: bool,
    pub selected: Option<SessionKey>,
    pub details: BTreeMap<SessionKey, Result<Option<SessionSummary>, String>>,
}
impl Browser {
    pub(crate) fn worktree_status_revision(&self, root: &std::path::Path) -> u64 {
        self.worktree_status_revisions
            .get(root)
            .copied()
            .unwrap_or(0)
    }

    pub fn new(specs: Vec<SourceSpec>) -> Self {
        Self {
            cache: None,
            reviewing: BTreeSet::new(),
            unseen_completions: BTreeMap::new(),
            input_times: BTreeMap::new(),
            view_revision: 0,
            deep_search: false,
            search_cache: BTreeMap::new(),
            ownership: BTreeMap::new(),
            project_roots: RefCell::new(BTreeMap::new()),
            git_generation: 0,
            retired_repositories: BTreeSet::new(),
            repository_candidates: BTreeMap::new(),
            repository_errors: BTreeMap::new(),
            repositories: BTreeMap::new(),
            folder_parents: FolderParents::default(),
            worktree_order: BTreeMap::new(),
            worktree_status: BTreeMap::new(),
            worktree_status_revisions: BTreeMap::new(),
            clean_worktree_heads: BTreeMap::new(),
            remembered_sessions: BTreeMap::new(),
            state_path: None,
            launch_folder: None,
            requested_workspace: None,
            state_warning: None,
            generation: 0,
            sources: (0..specs.len()).map(|_| SourceState::default()).collect(),
            specs,
            folders: BTreeMap::new(),
            terminal_folders: BTreeSet::new(),
            hosted_sessions: BTreeMap::new(),
            folder: FolderFilter::All,
            initial_folder: None,
            focus_root: None,
            focus_notice: None,
            expanded: BTreeSet::from([PathBuf::from("/")]),
            subagent_groups: BTreeMap::new(),
            query: String::new(),
            include_archived: false,
            selected: None,
            details: BTreeMap::new(),
        }
    }
    pub fn last_user_input(&self, key: &SessionKey) -> Option<i64> {
        self.input_times.get(key).copied()
    }

    pub(crate) fn enable_view_cache(&mut self) {
        self.cache = Some(RefCell::new(BrowserCache::default()));
    }

    pub(crate) fn view_cache_enabled(&self) -> bool {
        self.cache.is_some()
    }

    pub(crate) fn invalidate_views(&mut self) {
        self.view_revision = self.view_revision.wrapping_add(1);
        if let Some(cache) = &mut self.cache {
            let cache = cache.get_mut();
            cache.visible = None;
            cache.folders = None;
            cache.projects = None;
        }
    }

    fn invalidate_catalog(&mut self) {
        if let Some(cache) = &mut self.cache {
            cache.get_mut().catalog = None;
        }
        self.invalidate_views();
    }

    pub(crate) fn folder_scope(&self) -> FolderScope {
        FolderScope {
            initial: self.initial_folder.clone(),
            focus: self.focus_root.clone(),
            expanded: self.expanded.clone(),
            archived: self.include_archived,
        }
    }

    pub fn select_folder(&mut self, next: FolderFilter) {
        if self.focus_root.as_ref().is_some_and(
            |root| !matches!(&next, FolderFilter::Path(path) if self.path_in_subtree(path, root)),
        ) {
            self.focus_root = None;
            self.focus_notice =
                Some("Folder focus cleared: navigated outside the focused folder.".into());
        }
        if let (FolderFilter::Path(path), Some(key)) = (&self.folder, &self.selected) {
            self.remembered_sessions.insert(path.clone(), key.clone());
        }
        self.selected = match &next {
            FolderFilter::Path(p) => self.remembered_sessions.get(p).cloned(),
            _ => None,
        };
        self.folder = next;
        self.reconcile(0);
    }
    pub fn install_repository(&mut self, repo: crate::git::Repository) {
        let new_project = repo
            .worktrees
            .first()
            .filter(|_| !self.repositories.contains_key(&repo.common_dir))
            .map(|main| main.path.clone());
        self.repositories.insert(repo.common_dir.clone(), repo);
        self.folder_parents = FolderParents::from_inventory(&self.repositories);
        if let Some(main) = new_project {
            self.expanded
                .extend(self.folder_parents.ancestors(&main).map(PathBuf::from));
        }
        self.invalidate_views();
    }
    pub(crate) fn checkout_branch_status<'a>(
        &self,
        repo: &crate::git::Repository,
        tree: &'a crate::git::Worktree,
    ) -> Option<&'a crate::git::BranchStatus> {
        if self.repository_errors.contains_key(&repo.common_dir)
            || matches!(
                self.folders.get(&tree.path),
                Some(FolderStatus::Unlinked | FolderStatus::Inaccessible { .. })
            )
        {
            None
        } else {
            tree.branch_status.as_ref()
        }
    }

    pub fn apply_inventory(
        &mut self,
        generation: u64,
        id: PathBuf,
        result: Result<crate::git::Repository, String>,
    ) -> Vec<PathBuf> {
        if generation != self.git_generation || self.retired_repositories.contains(&id) {
            return vec![];
        }
        let repo = match result {
            Ok(repo) => repo,
            Err(error) => {
                self.repository_errors.insert(id, error);
                self.invalidate_views();
                return vec![];
            }
        };
        self.repository_errors.remove(&id);
        let removed: Vec<_> = self
            .repositories
            .get(&id)
            .into_iter()
            .flat_map(|r| &r.worktrees)
            .filter(|old| !repo.worktrees.iter().any(|new| new.path == old.path))
            .map(|w| w.path.clone())
            .collect();
        let invalid: Vec<_> = self.ownership.iter().filter(|(_, record)| matches!(record.effective(),
            Some(crate::git_discovery::Outcome::Repository { repository, root: Some(root) }) if repository.common_dir == id && removed.contains(root)))
            .map(|(path,_)| path.clone()).collect();
        for path in &invalid {
            self.ownership.remove(path);
        }
        self.install_repository(repo);
        invalid
    }
    /// Keep unrelated repositories current during a native metadata refresh.
    pub fn invalidate_git_repository(
        &mut self,
        id: &std::path::Path,
        topology: bool,
    ) -> Vec<PathBuf> {
        self.repository_errors
            .insert(id.to_owned(), "Refreshing worktree information".into());
        let mut paths = Vec::new();
        for (path, record) in &mut self.ownership {
            if (topology || record.stale())
                && matches!(record.effective(), Some(crate::git_discovery::Outcome::Repository { repository, .. }) if repository.common_dir == id)
            {
                paths.push(path.clone());
                record.previous = record.effective().cloned();
                record.outcome = None;
            }
        }
        self.invalidate_views();
        paths
    }
    pub fn invalidate_git(&mut self) {
        self.git_generation += 1;
        self.invalidate_views();
        self.retired_repositories.clear();
        for id in self.repositories.keys() {
            self.repository_errors
                .insert(id.clone(), "Refreshing worktree information".into());
        }
        for record in self.ownership.values_mut() {
            record.previous = record.effective().cloned();
            record.outcome = None;
            record.generation = self.git_generation;
        }
    }
    pub fn apply_ownership(
        &mut self,
        generation: u64,
        path: PathBuf,
        outcome: crate::git_discovery::Outcome,
    ) {
        if self.record_ownership(generation, path, outcome) {
            self.reconcile(0);
        }
    }

    pub(crate) fn record_ownership(
        &mut self,
        generation: u64,
        path: PathBuf,
        outcome: crate::git_discovery::Outcome,
    ) -> bool {
        if generation != self.git_generation {
            return false;
        }
        if let crate::git_discovery::Outcome::Repository { repository, .. } = &outcome {
            if self.retired_repositories.contains(&repository.common_dir) {
                return false;
            }
            self.repository_candidates
                .entry(repository.common_dir.clone())
                .or_default()
                .insert(path.clone());
        }
        let previous = self
            .ownership
            .get(&path)
            .and_then(|r| r.effective())
            .cloned();
        self.ownership.insert(
            path,
            crate::git_discovery::Ownership {
                generation,
                outcome: Some(outcome),
                previous,
            },
        );
        self.invalidate_views();
        true
    }
    pub fn retire_repositories(&mut self) -> Vec<PathBuf> {
        self.retire_repositories_except(&BTreeSet::new())
    }
    pub fn retire_repositories_except(&mut self, pending: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
        use crate::git_discovery::Outcome;
        let retired: Vec<_> = self.repositories.keys().filter(|id| {
            !pending.contains(*id) && self.repository_candidates.get(*id).is_some_and(|paths| !paths.is_empty() && paths.iter().all(|path| {
                self.ownership.get(path).is_some_and(|record| record.generation == self.git_generation && match &record.outcome {
                    Some(Outcome::NotRepository) => true,
                    Some(Outcome::Repository { repository, .. }) => &repository.common_dir != *id,
                    _ => false,
                })
            })) && !self.ownership.values().any(|r| matches!(&r.outcome, Some(Outcome::Repository { repository, .. }) if &repository.common_dir == *id))
        }).cloned().collect();
        for id in &retired {
            self.repositories.remove(id);
            self.worktree_order.remove(id);
            self.repository_errors.remove(id);
            self.repository_candidates.remove(id);
            self.retired_repositories.insert(id.clone());
        }
        if !retired.is_empty() {
            self.folder_parents = FolderParents::from_inventory(&self.repositories);
            self.invalidate_views();
        }
        retired
    }
    pub fn navigation_ancestors(&self) -> Vec<FolderFilter> {
        self.navigation_ancestors_in(&self.folder_tree())
    }
    pub(crate) fn navigation_ancestors_in(&self, rows: &[FolderRow]) -> Vec<FolderFilter> {
        let mut stack: Vec<(usize, FolderFilter)> = Vec::new();
        for row in rows {
            while stack.last().is_some_and(|(depth, _)| *depth >= row.depth) {
                stack.pop();
            }
            if row.filter == self.folder {
                return stack.into_iter().rev().map(|(_, filter)| filter).collect();
            }
            stack.push((row.depth, row.filter.clone()));
        }
        vec![]
    }
    pub fn recover_navigation(&mut self, ancestors: &[FolderFilter], selected: Option<SessionKey>) {
        let missing = matches!(&self.folder, FolderFilter::Path(path)
            if self.focus_root.as_ref() != Some(path) && matches!(self.folders.get(path), Some(FolderStatus::Unlinked))
            && !self.repositories.values().any(|repo| repo.worktrees.iter().any(|worktree| &worktree.path == path)));
        let mut rows = self.folder_rows();
        if missing || !rows.iter().any(|r| r.filter == self.folder) {
            if let FolderFilter::Path(path) = &self.folder {
                self.expanded
                    .extend(self.folder_parents.ancestors(path).map(PathBuf::from));
                rows = self.folder_rows();
            }
            if missing || !rows.iter().any(|r| r.filter == self.folder) {
                if let Some(target) = ancestors
                    .iter()
                    .find(|a| rows.iter().any(|r| &r.filter == *a))
                {
                    self.folder = target.clone();
                } else {
                    self.folder = if let Some(root) = &self.focus_root {
                        FolderFilter::Path(root.clone())
                    } else if missing {
                        FolderFilter::Unlinked
                    } else {
                        rows.first()
                            .map(|r| r.filter.clone())
                            .unwrap_or(FolderFilter::Unknown)
                    };
                }
            }
        }
        self.selected = selected;
        self.reconcile(0);
    }
    pub(crate) fn checkout_root(&self, path: &std::path::Path) -> Option<&std::path::Path> {
        match self.ownership.get(path).and_then(|r| r.effective()) {
            Some(crate::git_discovery::Outcome::Repository { root, .. }) => root.as_deref(),
            _ => None,
        }
    }
    pub(crate) fn conversation_root<'a>(
        &'a self,
        session: &'a SessionSummary,
    ) -> Option<&'a std::path::Path> {
        let cwd = session.cwd.as_deref()?;
        cwd.is_absolute()
            .then(|| self.checkout_root(cwd).unwrap_or(cwd))
    }

    pub(crate) fn open_conversation_families<'a>(
        &self,
        retained: impl Iterator<Item = &'a SessionSummary>,
    ) -> Vec<(SessionSummary, RuntimeStatus)> {
        let mut rows = self.open_sessions();
        for session in retained {
            if !rows.iter().any(|(row, _)| row.key == session.key)
                && (self.include_archived || !session.archived)
            {
                rows.push((session.clone(), self.runtime_status(&session.key)));
            }
        }
        self.append_open_session_ancestors(&mut rows, |child, parent| {
            (self.include_archived || !parent.archived)
                && self.conversation_root(child).is_some()
                && self.conversation_root(child) == self.conversation_root(parent)
                && self.focus_root.as_deref().is_none_or(|scope| {
                    parent
                        .cwd
                        .as_ref()
                        .is_some_and(|cwd| self.path_in_subtree(cwd, scope))
                })
        });
        rows
    }

    pub(crate) fn activity_sessions(&self) -> (Vec<(SessionSummary, RuntimeStatus)>, usize) {
        let mut sessions = self.open_sessions();
        let open_count = sessions.len();
        self.append_open_session_ancestors(&mut sessions, |_, _| true);
        (sessions, open_count)
    }

    fn append_open_session_ancestors(
        &self,
        rows: &mut Vec<(SessionSummary, RuntimeStatus)>,
        include: impl Fn(&SessionSummary, &SessionSummary) -> bool,
    ) {
        let mut seen: BTreeSet<_> = rows
            .iter()
            .map(|(session, _)| session.key.clone())
            .collect();
        let mut cursor = 0;
        while let Some((child, _)) = rows.get(cursor) {
            cursor += 1;
            let Some(parent) = child
                .display_parent_key()
                .filter(|key| !seen.contains(key))
                .and_then(|key| self.saved_session(&key))
            else {
                continue;
            };
            if !include(child, &parent) {
                continue;
            }
            seen.insert(parent.key.clone());
            let status = self.runtime_status(&parent.key);
            rows.push((parent, status));
        }
    }

    pub(crate) fn conversation_ancestors(&self, key: &SessionKey) -> Vec<SessionKey> {
        let mut seen = BTreeSet::from([key.clone()]);
        let mut result = Vec::new();
        let mut current = key.clone();
        while let Some(session) = self.saved_session(&current).or_else(|| {
            self.unsaved_live_sessions()
                .find(|session| session.key == current)
                .cloned()
        }) {
            let Some(parent) = session
                .display_parent_key()
                .filter(|parent| seen.insert(parent.clone()))
            else {
                break;
            };
            let Some(summary) = self.saved_session(&parent) else {
                break;
            };
            if self.conversation_root(&session).is_none()
                || self.conversation_root(&session) != self.conversation_root(&summary)
                || (!self.include_archived && summary.archived)
            {
                break;
            }
            current = parent.clone();
            result.push(parent);
        }
        result
    }
    pub fn scope_label(&self) -> String {
        "Sessions".into()
    }
    fn subtree_matches(&self, session: &SessionSummary, filter: &FolderFilter) -> bool {
        let Some(cwd) = &session.cwd else {
            return self.matches_folder(session, filter);
        };
        match filter {
            FolderFilter::Path(path) => self.path_in_subtree(cwd, path),
            _ => self.matches_folder(session, filter),
        }
    }

    /// Membership follows the displayed tree, including projected worktrees.
    pub fn path_in_subtree(&self, cwd: &std::path::Path, root: &std::path::Path) -> bool {
        self.folder_parents.ancestors(cwd).any(|path| path == root)
    }

    pub fn toggle_folder_focus(&mut self) {
        if self.focus_root.take().is_none() {
            if let FolderFilter::Path(path) = &self.folder {
                self.focus_root = Some(path.clone());
            }
        }
        self.reconcile(0);
    }

    // Collapsed ancestors outside the focus must not suppress the focused root.
    fn tree_expanded(&self, path: &std::path::Path) -> bool {
        self.expanded.contains(path)
            || self
                .focus_root
                .as_ref()
                .is_some_and(|root| root != path && self.path_in_subtree(root, path))
    }

    pub(crate) fn expand_selected_folder_with_children(&mut self) -> bool {
        let FolderFilter::Path(path) = &self.folder else {
            return false;
        };
        if self.tree_expanded(path) {
            return false;
        }

        // Use the displayed tree to account for worktree placement and folder scope.
        self.expanded.insert(path.clone());
        let rows = self.folder_rows();
        let reveals_child = rows
            .iter()
            .position(|row| row.filter == self.folder)
            .is_some_and(|index| {
                rows.get(index + 1)
                    .is_some_and(|next| next.depth > rows[index].depth)
            });
        if !reveals_child {
            self.expanded.remove(path);
        }
        reveals_child
    }

    /// Select an absolute, lexically normalized folder before discovery begins.
    pub fn open_folder(&mut self, path: PathBuf) {
        self.expanded
            .extend(self.folder_parents.ancestors(&path).map(PathBuf::from));
        self.select_folder(FolderFilter::Path(path.clone()));
        self.initial_folder = Some(path);
        self.reconcile(0);
    }

    pub fn begin_refresh(&mut self) {
        self.begin_refresh_after(None);
    }

    fn begin_refresh_after(&mut self, stopped: Option<&[SessionKey]>) {
        self.project_roots.get_mut().clear();
        self.invalidate_catalog();
        self.search_cache.clear();
        self.generation += 1;
        self.folders.clear();
        self.details.clear();
        for source in &mut self.sources {
            // Preserve partial first-load observations through a cancelled refresh.
            source.committed.append(&mut source.staging);
            if let Some(keys) = stopped {
                for key in keys {
                    // Keep other Activity rows usable while the new generation is loading.
                    source.live.remove(key);
                    source.live_folders.remove(key);
                    source.live_sessions.remove(key);
                    source.unsaved_live_sessions.remove(key);
                    source.standalone.remove(key);
                    source.standalone_waiting.remove(key);
                }
            } else {
                source.live.clear();
                source.live_folders.clear();
                source.live_sessions.clear();
                source.unsaved_live_sessions.clear();
                source.standalone.clear();
                source.standalone_waiting.clear();
                source.live_checked = false;
                source.live_error = None;
            }
            source.loading = true;
            source.error = None;
            source.warnings.clear();
            source.provider = None;
        }
    }

    pub(crate) fn remove_session(&mut self, key: &SessionKey) {
        let old_index = self
            .visible()
            .iter()
            .position(|session| Some(&session.key) == self.selected.as_ref())
            .unwrap_or(0);
        for source in &mut self.sources {
            source.committed.remove(key);
            source.staging.remove(key);
            source.live.remove(key);
            source.live_folders.remove(key);
            source.live_sessions.remove(key);
            source.standalone.remove(key);
            source.standalone_waiting.remove(key);
            source.live_titles.remove(key);
        }
        self.details.remove(key);
        self.search_cache.remove(key);
        self.remembered_sessions.retain(|_, saved| saved != key);
        self.invalidate_catalog();
        self.reconcile(old_index);
    }

    pub(crate) fn mark_session_archived(&mut self, key: &SessionKey) {
        let old_index = self
            .visible()
            .iter()
            .position(|session| Some(&session.key) == self.selected.as_ref())
            .unwrap_or(0);
        for source in &mut self.sources {
            for inventory in [&mut source.committed, &mut source.staging] {
                if let Some(session) = inventory.get_mut(key) {
                    session.archived = true;
                }
            }
        }
        self.invalidate_catalog();
        self.reconcile(old_index);
    }

    pub fn resume_provider(&self, key: &SessionKey) -> Result<Arc<Provider>, String> {
        let source = self
            .sources
            .iter()
            .find(|s| s.contains(key))
            .ok_or("Session is no longer in the inventory; refresh first.")?;
        if source.loading {
            return Err("Wait for this source to finish loading before resuming.".into());
        }
        source
            .provider
            .clone()
            .ok_or_else(|| "Source is unavailable; refresh before resuming.".into())
    }
    pub fn mode_label(&self) -> &'static str {
        if self
            .specs
            .iter()
            .all(|s| matches!(s, SourceSpec::Fixture(_)))
        {
            "Fixture data"
        } else {
            "Live Codex sessions"
        }
    }
    pub fn loading(&self) -> bool {
        self.sources.iter().any(|s| s.loading)
    }
    /// Complete CLI discovery without extending the interactive startup path.
    pub async fn cli_inventory(&self) -> (Vec<SessionSummary>, Vec<SourceDiagnostic>) {
        let mut diagnostics = self.diagnostics();
        let mut sessions = self.visible();
        let mut positions: BTreeMap<_, _> = sessions
            .iter()
            .enumerate()
            .map(|(i, s)| (s.key.clone(), i))
            .collect();
        for (spec, diagnostic) in self.specs.iter().zip(&mut diagnostics) {
            let SourceSpec::Codex { binary, source } = spec else {
                continue;
            };
            if !diagnostic.complete {
                continue;
            }
            match crate::providers::codex_inventory::side_chats(binary, source).await {
                Ok(chats) => {
                    for chat in chats {
                        if let Some(&index) = positions.get(&chat.key) {
                            let row = &mut sessions[index];
                            if row.created_at != chat.created_at
                                || row.cwd != chat.cwd
                                || row.archived != chat.archived
                                || (row.attached_to_thread_id.is_some()
                                    && row.attached_to_thread_id != chat.attached_to_thread_id)
                            {
                                diagnostic.complete = false;
                                diagnostic.error = Some(format!(
                                    "Conflicting side chat records for {}",
                                    chat.key.native_id
                                ));
                                break;
                            }
                            row.attached_to_thread_id = chat.attached_to_thread_id;
                        } else if self.include_archived || !chat.archived {
                            positions.insert(chat.key.clone(), sessions.len());
                            sessions.push(chat);
                        }
                    }
                }
                Err(e) => {
                    diagnostic.complete = false;
                    diagnostic.error = Some(format!("Side chat inventory: {e}"));
                }
            }
        }
        (sessions, diagnostics)
    }

    pub fn diagnostics(&self) -> Vec<SourceDiagnostic> {
        self.sources
            .iter()
            .zip(&self.specs)
            .map(|(s, spec)| SourceDiagnostic {
                source: spec.label(),
                complete: !s.loading && s.error.is_none() && s.warnings.is_empty(),
                error: s.error.clone(),
                warnings: s.warnings.clone(),
            })
            .collect()
    }
    fn observed_keys(&self) -> impl Iterator<Item = &SessionKey> {
        self.hosted_sessions.keys().chain(
            self.sources
                .iter()
                .flat_map(|source| source.live.keys().chain(source.standalone.keys())),
        )
    }

    pub(crate) fn observed_statuses(&self) -> BTreeMap<SessionKey, RuntimeStatus> {
        self.observed_keys()
            .map(|key| (key.clone(), self.runtime_status(key)))
            .collect()
    }

    // Follow only explicit attachments. Spawned agents share the display tree
    // but do not share the window's working indicator.
    fn attachment_root(&self, key: &SessionKey) -> Option<SessionKey> {
        let mut current = key.clone();
        let mut seen = BTreeSet::new();
        while let Some(parent) = self.sources.iter().rev().find_map(|source| {
            source
                .summary(&current)
                .and_then(|row| row.attached_to_thread_id.as_deref())
                .or_else(|| source.live_attachment(&current))
        }) {
            if !seen.insert(parent) {
                return None;
            }
            current.native_id = parent.to_owned();
        }
        Some(current)
    }

    pub(crate) fn linked_chat_running(&self, active: &SessionKey) -> bool {
        let Some(root) = self.attachment_root(active) else {
            return false;
        };
        self.observed_keys().any(|key| {
            key != active
                && key.provider == active.provider
                && key.source_id == active.source_id
                && self.runtime_status(key) == RuntimeStatus::Running
                && self.attachment_root(key).as_ref() == Some(&root)
        })
    }

    pub(crate) fn display_status(
        &self,
        key: &SessionKey,
        runtime: RuntimeStatus,
    ) -> crate::domain::DisplayStatus {
        let reviewing = self.reviewing.contains(key)
            && !matches!(
                runtime,
                RuntimeStatus::Waiting { .. } | RuntimeStatus::Error
            );
        crate::domain::DisplayStatus {
            runtime,
            reviewing,
            finished: !reviewing
                && runtime == RuntimeStatus::Idle
                && self.unseen_completions.contains_key(key),
        }
    }

    pub fn runtime_status(&self, key: &SessionKey) -> RuntimeStatus {
        let primary = self
            .sources
            .iter()
            .find_map(|source| source.live.get(key).copied())
            .or_else(|| {
                self.hosted_sessions
                    .get(key)
                    .and_then(|session| session.status)
            });
        if let Some(status) = primary {
            // Codex can keep working while an async question awaits a reply.
            if status == RuntimeStatus::Running
                && self.standalone_waiting(key).is_some()
                && let Some(waiting @ RuntimeStatus::Waiting { .. }) = self.standalone_status(key)
            {
                return waiting;
            }
            return status;
        }
        if let Some(status) = self.standalone_status(key) {
            return status;
        }
        if self.sources.iter().zip(&self.specs).any(|(source, spec)| {
            source.live_checked
                && matches!(spec, SourceSpec::Codex { source: config, .. }
                if key.provider.0 == "codex" && config.id == key.source_id)
        }) {
            return RuntimeStatus::Unloaded;
        }
        RuntimeStatus::Unknown
    }

    pub(crate) fn standalone_status(&self, key: &SessionKey) -> Option<RuntimeStatus> {
        self.sources
            .iter()
            .find_map(|source| source.standalone.get(key).map(|(status, _)| *status))
    }

    pub fn standalone_waiting(&self, key: &SessionKey) -> Option<&NativeWaiting> {
        self.sources
            .iter()
            .find_map(|source| source.standalone_waiting.get(key))
    }

    pub(crate) fn saved_session(&self, key: &SessionKey) -> Option<SessionSummary> {
        self.sources
            .iter()
            .rev()
            .find_map(|source| Some(source.display_summary(source.summary(key)?)))
    }

    pub(crate) fn set_hosted_sessions(
        &mut self,
        sessions: BTreeMap<SessionKey, HostedSession>,
    ) -> bool {
        if self.hosted_sessions == sessions {
            return false;
        }
        self.hosted_sessions = sessions;
        self.invalidate_views();
        true
    }

    pub(crate) fn open_sessions(&self) -> Vec<(SessionSummary, RuntimeStatus)> {
        let keys: BTreeSet<_> = self
            .hosted_sessions
            .keys()
            .chain(self.reviewing.iter())
            .chain(self.sources.iter().flat_map(|source| {
                source
                    .live
                    .keys()
                    .chain(source.standalone.keys())
                    .chain(source.unsaved_live_sessions.keys())
            }))
            .collect();
        let mut rows: Vec<_> = keys
            .into_iter()
            .filter_map(|key| {
                let hosted = self.hosted_sessions.get(key);
                let mut status = self.runtime_status(key);
                if matches!(status, RuntimeStatus::Unloaded | RuntimeStatus::Unknown) {
                    status = hosted
                        .and_then(|session| session.status)
                        .filter(|status| *status != RuntimeStatus::Unloaded)
                        .or(self
                            .standalone_status(key)
                            .filter(|status| *status != RuntimeStatus::Unloaded))
                        .or_else(|| {
                            (hosted.is_some()
                                || self.reviewing.contains(key)
                                || (status == RuntimeStatus::Unknown
                                    && self.is_unsaved_live_session(key)))
                            .then_some(RuntimeStatus::Unknown)
                        })?;
                }
                let mut session = self
                    .saved_session(key)
                    .or_else(|| {
                        self.sources
                            .iter()
                            .find_map(|source| source.unsaved_live_sessions.get(key).cloned())
                    })
                    .or_else(|| {
                        let hosted = hosted?;
                        Some(SessionSummary {
                            key: key.clone(),
                            title: hosted.title.clone(),
                            cwd: Some(hosted.folder.clone()),
                            created_at: 0,
                            updated_at: 0,
                            archived: false,
                            can_accept_direct_input: None,
                            source_kind: None,
                            attached_to_thread_id: None,
                            subagent: None,
                            git: None,
                        })
                    })?;
                if let Some(hosted) = hosted {
                    if self.live_context_title(key).is_none() && session.context_title().is_none() {
                        session.title.clone_from(&hosted.title);
                    }
                    if session.cwd.is_none() {
                        session.cwd = Some(hosted.folder.clone());
                    }
                }
                (self.include_archived || !session.archived).then_some((session, status))
            })
            .collect();
        rows.sort_by(|(a, a_status), (b, b_status)| {
            self.display_status(&a.key, *a_status)
                .open_priority()
                .cmp(&self.display_status(&b.key, *b_status).open_priority())
                .then(b.created_at.cmp(&a.created_at))
                .then(a.key.cmp(&b.key))
        });
        rows
    }

    pub fn folder_activity(&self, filter: &FolderFilter) -> RuntimeStatus {
        let mut status = RuntimeStatus::Unknown;
        for session in self
            .all()
            .into_iter()
            .chain(self.unsaved_live_sessions().cloned())
            .filter(|s| self.include_archived || !s.archived)
        {
            let matches = self.subtree_matches(&session, filter);
            if !matches {
                continue;
            }
            match self.runtime_status(&session.key) {
                waiting @ RuntimeStatus::Waiting { .. } => return waiting,
                RuntimeStatus::Running => status = RuntimeStatus::Running,
                RuntimeStatus::Idle if status != RuntimeStatus::Running => {
                    status = RuntimeStatus::Idle
                }
                _ => {}
            }
        }
        status
    }
    pub fn all(&self) -> Vec<SessionSummary> {
        if self.cache.is_none() {
            return self.merge_catalog();
        }
        self.catalog().as_ref().clone()
    }
    pub(crate) fn catalog(&self) -> Arc<Vec<SessionSummary>> {
        let Some(cache) = &self.cache else {
            return Arc::new(self.merge_catalog());
        };
        if let Some(catalog) = &cache.borrow().catalog {
            return catalog.clone();
        }
        let catalog = Arc::new(self.merge_catalog());
        cache.borrow_mut().catalog = Some(catalog.clone());
        catalog
    }
    fn merge_catalog(&self) -> Vec<SessionSummary> {
        let mut records = BTreeMap::new();
        for source in &self.sources {
            for session in source
                .standalone
                .values()
                .filter_map(|(_, summary)| summary.as_ref())
                .chain(source.live_sessions.values())
                .chain(source.committed.values())
                .chain(source.staging.values())
            {
                records.insert(session.key.clone(), source.display_summary(session));
            }
        }
        records.into_values().collect()
    }

    pub(crate) fn unsaved_live_sessions(&self) -> impl Iterator<Item = &SessionSummary> {
        self.sources.iter().flat_map(|source| {
            source
                .unsaved_live_sessions
                .values()
                .filter(|session| !source.contains(&session.key))
        })
    }

    pub(crate) fn is_unsaved_live_session(&self, key: &SessionKey) -> bool {
        self.sources
            .iter()
            .any(|source| source.unsaved_live_sessions.contains_key(key) && !source.contains(key))
    }

    pub(crate) fn live_context_title(&self, key: &SessionKey) -> Option<&str> {
        self.sources
            .iter()
            .find_map(|source| source.live_titles.get(key).map(String::as_str))
    }

    pub(crate) fn inventory_context_title(&self, key: &SessionKey) -> Option<&str> {
        self.sources
            .iter()
            .rev()
            .find_map(|source| source.summary(key))
            .and_then(SessionSummary::context_title)
    }

    pub(crate) fn sole_live_context_key(&self, folder: &std::path::Path) -> Option<&SessionKey> {
        if self
            .sources
            .iter()
            .zip(&self.specs)
            .any(|(source, spec)| matches!(spec, SourceSpec::Codex { .. }) && !source.live_checked)
        {
            return None;
        }
        let mut matches = self
            .sources
            .iter()
            .flat_map(|source| {
                source
                    .live_folders
                    .iter()
                    .map(move |(key, path)| (source, key, path))
            })
            .filter(|(_, key, path)| key.provider.0 == "codex" && path.as_path() == folder);
        let (source, key, _) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let live_archived = source
            .live_sessions
            .get(key)
            .is_some_and(|session| session.archived);
        (!live_archived
            && self
                .session_record(key)
                .is_some_and(|session| !session.archived))
        .then_some(key)
    }

    pub(crate) fn keys_with_prefix<'a>(
        &'a self,
        prefix: &'a SessionKey,
    ) -> impl Iterator<Item = &'a SessionKey> + 'a {
        self.sources.iter().flat_map(move |source| {
            let same_prefix = move |key: &&SessionKey| {
                key.provider == prefix.provider
                    && key.source_id == prefix.source_id
                    && key.native_id.starts_with(&prefix.native_id)
            };
            [&source.live_sessions, &source.staging, &source.committed]
                .into_iter()
                .flat_map(move |sessions| {
                    sessions
                        .range(prefix.clone()..)
                        .map(|(key, _)| key)
                        .take_while(same_prefix)
                })
                .chain(
                    source
                        .live
                        .range(prefix.clone()..)
                        .map(|(key, _)| key)
                        .take_while(same_prefix),
                )
                .chain(
                    source
                        .standalone
                        .range(prefix.clone()..)
                        .map(|(key, _)| key)
                        .take_while(same_prefix),
                )
        })
    }

    pub(crate) fn session_record(&self, key: &SessionKey) -> Option<&SessionSummary> {
        self.sources.iter().find_map(|source| {
            source
                .staging
                .get(key)
                .or_else(|| source.committed.get(key))
                .or_else(|| source.live_sessions.get(key))
        })
    }

    // A live move can reach thread/read before the next saved inventory refresh.
    pub(crate) fn terminal_session_folder(&self, key: &SessionKey) -> Option<&std::path::Path> {
        self.sources
            .iter()
            .find_map(|source| source.live_folders.get(key))
            .map(PathBuf::as_path)
            .or_else(|| self.session_folder(key).filter(|path| path.is_absolute()))
    }

    pub(crate) fn session_folder(&self, key: &SessionKey) -> Option<&std::path::Path> {
        self.session_record(key)
            .and_then(|session| session.cwd.as_deref())
    }

    pub fn visible(&self) -> Vec<SessionSummary> {
        if self.cache.is_none() {
            return self.matching_sessions(
                &self.query,
                !self.query.trim().is_empty(),
                false,
                crate::search::Scope::BrowserFocus,
            );
        }
        self.visible_rows().as_ref().clone()
    }
    pub(crate) fn visible_rows(&self) -> Arc<Vec<SessionSummary>> {
        let Some(cache) = &self.cache else {
            return Arc::new(self.visible());
        };
        let scope = SessionScope {
            folder: self.folder.clone(),
            focus: self.focus_root.clone(),
            query: self.query.clone(),
            archived: self.include_archived,
        };
        if let Some((key, rows)) = &cache.borrow().visible
            && *key == scope
        {
            return rows.clone();
        }
        let rows = Arc::new(self.matching_sessions(
            &self.query,
            !self.query.trim().is_empty(),
            false,
            crate::search::Scope::BrowserFocus,
        ));
        cache.borrow_mut().visible = Some((scope, rows.clone()));
        rows
    }
    pub(crate) fn folder_has_unarchived_sessions(&self, folder: &FolderFilter) -> bool {
        self.all()
            .iter()
            .any(|session| !session.archived && self.matches_folder(session, folder))
    }
    pub fn search_results(&self, query: &str) -> Vec<SessionSummary> {
        self.search_results_in(query, crate::search::Scope::BrowserFocus)
    }

    pub(crate) fn search_results_in(
        &self,
        query: &str,
        scope: crate::search::Scope<'_>,
    ) -> Vec<SessionSummary> {
        self.matching_sessions(query, true, self.deep_search, scope)
    }

    fn matching_sessions(
        &self,
        query: &str,
        searching: bool,
        deep: bool,
        scope: crate::search::Scope<'_>,
    ) -> Vec<SessionSummary> {
        let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let mut sessions: Vec<_> = self
            .catalog()
            .iter()
            .filter(|s| {
                (self.include_archived || !s.archived)
                    && match scope {
                        crate::search::Scope::BrowserFocus => {
                            self.focus_root.as_ref().is_none_or(|root| {
                                s.cwd
                                    .as_ref()
                                    .is_some_and(|cwd| self.path_in_subtree(cwd, root))
                            })
                        }
                        crate::search::Scope::Group(group) => self.matches_folder(s, group),
                        crate::search::Scope::Workspace(workspace) => s
                            .cwd
                            .as_deref()
                            .is_some_and(|path| self.workspace_contains_path(workspace, path)),
                        crate::search::Scope::Folder(root) => root.is_some_and(|root| {
                            root.has_root() && root.parent().is_none()
                                || s.cwd.as_deref().is_some_and(|cwd| {
                                    cwd.is_absolute() && self.path_in_subtree(cwd, root)
                                })
                        }),
                    }
                    && if searching && terms.is_empty() {
                        true
                    } else if searching {
                        let text = format!(
                            "{} {} {} {} {}",
                            s.title,
                            s.key.native_id,
                            s.cwd
                                .as_ref()
                                .map(|p| p.to_string_lossy())
                                .unwrap_or_default(),
                            s.key.provider.0,
                            s.git
                                .as_ref()
                                .and_then(|g| g.branch.as_deref())
                                .unwrap_or("")
                        )
                        .to_lowercase();
                        let content = if deep {
                            self.search_cache
                                .get(&s.key)
                                .filter(|c| c.current_for(s))
                                .map(|c| c.searchable.as_str())
                                .unwrap_or("")
                        } else {
                            ""
                        };
                        terms
                            .iter()
                            .all(|term| text.contains(term) || content.contains(term))
                    } else {
                        self.matches_folder(s, &self.folder)
                    }
            })
            .cloned()
            .collect();
        crate::app::visible_sessions(&mut sessions, self.include_archived);
        sessions
    }
    pub fn workspace_sessions(
        &self,
        workspace: &crate::workspace::Workspace,
        query: &str,
    ) -> Vec<SessionSummary> {
        self.search_results_in(query, crate::search::Scope::Workspace(workspace))
    }

    pub fn invalidate_workspace_membership(&mut self) {
        self.project_roots.get_mut().clear();
        self.invalidate_views();
    }

    pub(crate) fn workspace_contains_path(
        &self,
        workspace: &crate::workspace::Workspace,
        path: &Path,
    ) -> bool {
        if !path.is_absolute() {
            return false;
        }
        use crate::git_discovery::Outcome;
        let ownership = self
            .ownership
            .get(path)
            .and_then(|record| record.effective());
        match ownership {
            Some(Outcome::Repository { repository, .. }) => {
                workspace.common_dir() == Some(repository.common_dir.as_path())
            }
            Some(Outcome::NotRepository) if workspace.common_dir().is_none() => {
                if !workspace.is_project_folder() {
                    return path == workspace.root;
                }
                if !path.starts_with(&workspace.root) {
                    return false;
                }
                self.project_roots
                    .borrow_mut()
                    .entry(path.to_owned())
                    .or_insert_with(|| {
                        crate::workspace::nearest_marked_root(path).map(Path::to_owned)
                    })
                    .as_deref()
                    == Some(workspace.root.as_path())
            }
            // The resolver has already checked these two paths. Other sessions wait
            // for discovery to establish ownership, including for nested repositories.
            None => path == workspace.root || path == workspace.selected_path,
            _ => false,
        }
    }

    fn matches_folder(&self, session: &SessionSummary, folder: &FolderFilter) -> bool {
        match folder {
            FolderFilter::All => true,
            FolderFilter::Unlinked => session
                .cwd
                .as_ref()
                .is_some_and(|p| self.folders.get(p) == Some(&FolderStatus::Unlinked)),
            FolderFilter::Unknown => session.cwd.as_ref().is_none_or(|p| !p.is_absolute()),
            FolderFilter::Path(path) => session
                .cwd
                .as_deref()
                .is_some_and(|cwd| self.folder_matches_path(path, cwd)),
        }
    }

    pub(crate) fn folder_matches_path(
        &self,
        folder: &std::path::Path,
        cwd: &std::path::Path,
    ) -> bool {
        folder == cwd
            || (self.checkout_root(folder) == Some(folder)
                && self.checkout_root(cwd) == Some(folder))
    }
    /// Remember graph order per repository, including while another repository is viewed.
    pub fn order_worktrees<'a>(
        &mut self,
        repository: PathBuf,
        revision: u64,
        commits: impl Iterator<Item = &'a str>,
    ) {
        if self
            .worktree_order
            .get(&repository)
            .is_some_and(|(seen, _)| *seen == revision)
        {
            return;
        }
        let ranks = commits
            .enumerate()
            .map(|(rank, oid)| (oid.to_owned(), rank))
            .collect();
        self.worktree_order.insert(repository, (revision, ranks));
        self.invalidate_views();
    }

    pub(crate) fn set_terminal_folders(&mut self, folders: BTreeSet<PathBuf>) -> bool {
        if folders == self.terminal_folders {
            return false;
        }
        let may_lose_selection = matches!(&self.folder, FolderFilter::Path(path)
            if self.terminal_folders.difference(&folders).any(|cwd| cwd.starts_with(path)));
        let ancestors = may_lose_selection.then(|| self.navigation_ancestors());
        self.terminal_folders = folders;
        self.invalidate_views();
        if let Some(ancestors) = ancestors {
            if !self
                .folder_rows()
                .iter()
                .any(|row| row.filter == self.folder)
            {
                self.recover_navigation(&ancestors, self.selected.clone());
            }
        }
        true
    }

    pub(crate) fn terminal_folders(&self) -> impl Iterator<Item = &PathBuf> {
        self.terminal_folders.iter()
    }

    /// Search project names and local root names across the entire inventory.
    pub fn project_results(&self, query: &str) -> Vec<ProjectResult> {
        let projects = if let Some(cache) = &self.cache {
            let cached = cache
                .borrow()
                .projects
                .as_ref()
                .filter(|(archived, _)| *archived == self.include_archived)
                .map(|(_, projects)| projects.clone());
            cached.unwrap_or_else(|| {
                let projects = Arc::new(self.build_projects());
                cache.borrow_mut().projects = Some((self.include_archived, projects.clone()));
                projects
            })
        } else {
            Arc::new(self.build_projects())
        };
        let query = query.to_lowercase();
        projects
            .iter()
            .filter(|project| project.matches_filter(&query))
            .cloned()
            .collect()
    }

    fn build_projects(&self) -> Vec<ProjectResult> {
        let mut checkouts = BTreeSet::new();
        let mut projects = BTreeMap::new();
        for repository in self.repositories.values() {
            if let Some(main) = repository.worktrees.first() {
                projects.insert(main.path.clone(), crate::project::name(repository));
                checkouts.extend(repository.worktrees.iter().map(|w| w.path.as_path()));
            }
        }

        let catalog = self.catalog();
        let workspaces: BTreeSet<&Path> = catalog
            .iter()
            .chain(self.unsaved_live_sessions())
            .filter(|s| self.include_archived || !s.archived)
            .filter_map(|s| s.cwd.as_deref())
            .filter(|path| path.is_absolute())
            .collect();
        for path in workspaces {
            let in_repository = match self
                .ownership
                .get(path)
                .and_then(|record| record.effective())
            {
                Some(crate::git_discovery::Outcome::Repository { .. }) => true,
                Some(crate::git_discovery::Outcome::NotRepository) => false,
                _ => path
                    .ancestors()
                    .any(|ancestor| checkouts.contains(ancestor)),
            };
            if in_repository {
                continue;
            }
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned();
            projects.entry(path.to_owned()).or_insert(name);
        }
        let mut rows: Vec<_> = projects
            .into_iter()
            .map(|(root, name)| ProjectResult { name, root })
            .collect();
        rows.sort_by_cached_key(|row| row.name.to_lowercase());
        rows
    }

    pub fn folder_rows(&self) -> Vec<FolderRow> {
        if self.cache.is_none() {
            return self.build_folder_rows();
        }
        self.folder_tree().as_ref().clone()
    }

    pub(crate) fn folder_tree(&self) -> Arc<Vec<FolderRow>> {
        let Some(cache) = &self.cache else {
            return Arc::new(self.build_folder_rows());
        };
        let scope = self.folder_scope();
        if let Some((key, rows)) = &cache.borrow().folders
            && *key == scope
        {
            return rows.clone();
        }
        let rows = Arc::new(self.build_folder_rows());
        cache.borrow_mut().folders = Some((scope, rows.clone()));
        rows
    }

    fn build_folder_rows(&self) -> Vec<FolderRow> {
        let catalog = self.catalog();
        let sessions = || {
            catalog
                .iter()
                .chain(self.unsaved_live_sessions())
                .filter(|s| self.include_archived || !s.archived)
        };
        let mut directories = BTreeMap::<&PathBuf, FolderStatusCounts>::new();
        let mut unlinked = FolderStatusCounts::default();
        let mut unknown = FolderStatusCounts::default();
        for session in sessions() {
            let status = self.display_status(&session.key, self.runtime_status(&session.key));
            if self.matches_folder(session, &FolderFilter::Unlinked) {
                unlinked.record(status);
            }
            if self.matches_folder(session, &FolderFilter::Unknown) {
                unknown.record(status);
            }
            if let Some(cwd) = &session.cwd {
                directories.entry(cwd).or_default().record(status);
            }
        }
        let mut counts = BTreeMap::<&std::path::Path, FolderStatusCounts>::new();
        for (&cwd, totals) in &directories {
            for ancestor in self.folder_parents.ancestors(cwd) {
                counts.entry(ancestor).or_default().add(totals);
            }
        }
        let row = |filter, label, depth| {
            let status_counts = match &filter {
                FolderFilter::Unlinked => unlinked.clone(),
                FolderFilter::Unknown => unknown.clone(),
                FolderFilter::Path(path) => counts.get(path.as_path()).cloned().unwrap_or_default(),
                FolderFilter::All => FolderStatusCounts::default(),
            };
            FolderRow {
                checkout: None,
                has_children: false,
                filter,
                label,
                depth,
                count: status_counts.total(),
                status_counts,
            }
        };
        let mut rows = vec![
            row(FolderFilter::Unlinked, "Unlinked folders".into(), 0),
            row(FolderFilter::Unknown, "Unknown folders".into(), 0),
        ];
        let mut linked = BTreeMap::new();
        let mut checkouts = BTreeMap::new();
        for repo in self.repositories.values() {
            for (index, worktree) in repo.worktrees.iter().enumerate() {
                checkouts.insert(
                    worktree.path.as_path(),
                    FolderCheckout {
                        repository: repo.common_dir.clone(),
                        linked: index != 0,
                        status: self.checkout_branch_status(repo, worktree).cloned(),
                    },
                );
                if index == 0 {
                    continue;
                }
                let rank = self
                    .worktree_order
                    .get(&repo.common_dir)
                    .and_then(|(_, ranks)| ranks.get(worktree.head.as_ref()?))
                    .copied()
                    .unwrap_or(usize::MAX);
                linked.insert(worktree.path.as_path(), (repo, worktree, rank, index));
            }
        }
        let mut paths = BTreeSet::new();
        for path in directories
            .keys()
            .copied()
            .chain(self.initial_folder.iter())
            .chain(self.focus_root.iter())
            .chain(self.terminal_folders())
            .chain(
                self.repositories
                    .values()
                    .flat_map(|repo| repo.worktrees.iter().map(|w| &w.path)),
            )
            .filter(|path| path.is_absolute())
        {
            for ancestor in self.folder_parents.ancestors(path) {
                if !paths.insert(ancestor) {
                    break;
                }
            }
        }
        let mut children = BTreeMap::<_, Vec<_>>::new();
        for path in paths {
            children
                .entry(self.folder_parents.parent(path))
                .or_default()
                .push(path);
        }
        for siblings in children.values_mut() {
            // Linked checkouts precede ordinary folders. Tied commit ranks follow
            // inventory order, and ordinary siblings retain their path order.
            siblings.sort_by_key(|path| match linked.get(path) {
                Some((_, _, rank, index)) => (false, *rank, *index),
                None => (true, 0, 0),
            });
        }
        let mut stack = if let Some(root) = &self.focus_root {
            rows.clear();
            vec![(root.as_path(), 0)]
        } else {
            children
                .get(&None)
                .into_iter()
                .flatten()
                .rev()
                .map(|&path| (path, 0))
                .collect()
        };
        while let Some((path, depth)) = stack.pop() {
            let mut label = if let Some((repo, worktree, _, _)) = linked.get(path) {
                let branch = worktree
                    .branch
                    .as_deref()
                    .map(|name| name.trim_start_matches("refs/heads/").to_owned())
                    .unwrap_or_else(|| match &worktree.head {
                        Some(head) => {
                            format!("detached HEAD {}", head.chars().take(7).collect::<String>())
                        }
                        None => "detached HEAD".into(),
                    });
                let unavailable = matches!(
                    self.folders.get(path),
                    Some(FolderStatus::Unlinked | FolderStatus::Inaccessible { .. })
                );
                format!(
                    "{}{branch}{}{}",
                    crate::git::WORKTREE_MARKER,
                    if unavailable { " [unavailable]" } else { "" },
                    if self.repository_errors.contains_key(&repo.common_dir) {
                        " [stale]"
                    } else {
                        ""
                    }
                )
            } else {
                let status = match self.folders.get(path) {
                    Some(FolderStatus::Unlinked) => " [unlinked]",
                    Some(FolderStatus::Inaccessible { .. }) => " [inaccessible]",
                    _ => "",
                };
                format!(
                    "{}{status}",
                    path.file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                )
            };
            if self
                .worktree_status
                .get(path)
                .is_some_and(|s| s.as_ref().is_ok_and(|s| s.dirty()))
            {
                label.push_str(" *");
            }
            let mut folder = row(FolderFilter::Path(path.to_owned()), label, depth);
            folder.checkout = checkouts.remove(path);
            if let Some(descendants) = children.get(&Some(path)) {
                folder.has_children = true;
                if self.tree_expanded(path) {
                    stack.extend(descendants.iter().rev().map(|&child| (child, depth + 1)));
                }
            }
            rows.push(folder);
        }
        rows
    }
    pub fn move_selection(&mut self, delta: isize) {
        let visible = self.visible();
        if visible.is_empty() {
            self.selected = None;
            return;
        }
        let current = visible
            .iter()
            .position(|s| Some(&s.key) == self.selected.as_ref())
            .unwrap_or(0);
        let next = current.saturating_add_signed(delta).min(visible.len() - 1);
        self.selected = Some(visible[next].key.clone());
    }
    pub fn reconcile(&mut self, old_index: usize) {
        let rows = self.visible_rows();
        if !rows.iter().any(|s| Some(&s.key) == self.selected.as_ref()) {
            self.selected = rows
                .get(old_index.min(rows.len().saturating_sub(1)))
                .map(|s| s.key.clone());
        }
    }
    /// Cheaply reject repeated provider snapshots before rebuilding selection.
    pub fn update_changes(&self, update: &Update) -> bool {
        if update.generation() != self.generation {
            return false;
        }
        match update {
            Update::StandaloneLive {
                source,
                threads,
                waiting,
                ..
            } => {
                let state = &self.sources[*source];
                state.standalone != *threads || state.standalone_waiting != *waiting
            }
            Update::Live {
                source,
                statuses,
                folders,
                sessions,
                unsaved,
                titles,
                error,
                ..
            } => {
                let state = &self.sources[*source];
                state.live_checked != error.is_none()
                    || state.live_error != *error
                    || if error.is_some() {
                        !state.live.is_empty()
                            || !state.live_sessions.is_empty()
                            || !state.unsaved_live_sessions.is_empty()
                    } else {
                        state.live != *statuses
                            || state.live_folders != *folders
                            || state.live_sessions != *sessions
                            || state.unsaved_live_sessions != *unsaved
                            || state.live_titles != *titles
                    }
            }
            Update::Folder { path, status, .. } => self.folders.get(path) != Some(status),
            Update::Detail { key, value, .. } => self.details.get(key) != Some(value.as_ref()),
            Update::Page {
                source,
                sessions,
                warnings,
                ..
            } => {
                !warnings.is_empty()
                    || sessions.iter().any(|session| {
                        self.sources[*source]
                            .staging
                            .get(&session.key)
                            .is_none_or(|old| old.updated_at < session.updated_at)
                    })
            }
            Update::Finished { source, error, .. } => {
                let state = &self.sources[*source];
                state.loading || !state.staging.is_empty() || state.error != *error
            }
            Update::Ready {
                source, provider, ..
            } => self.sources[*source]
                .provider
                .as_ref()
                .is_none_or(|old| !Arc::ptr_eq(old, provider)),
        }
    }
    pub fn apply(&mut self, update: Update) {
        if !self.update_changes(&update) {
            return;
        }
        let mut pending = None;
        self.apply_deferred(update, &mut pending);
        self.finish_updates(&mut pending);
    }

    /// The UI drains a bounded batch. Capture the previous cursor once and
    /// reconcile against the final rows, preserving live status boundaries.
    pub(crate) fn finish_updates(&mut self, pending: &mut Option<usize>) {
        if let Some(index) = pending.take() {
            self.reconcile(index);
        }
    }

    pub(crate) fn apply_deferred(&mut self, update: Update, pending: &mut Option<usize>) {
        let rebuild_catalog = matches!(
            &update,
            Update::Page { .. }
                | Update::Finished { .. }
                | Update::Live { .. }
                | Update::StandaloneLive { .. }
        );
        let rebuild_views = rebuild_catalog || matches!(&update, Update::Folder { .. });
        pending.get_or_insert_with(|| {
            self.visible_rows()
                .iter()
                .position(|s| Some(&s.key) == self.selected.as_ref())
                .unwrap_or(0)
        });
        match update {
            Update::StandaloneLive {
                source,
                threads,
                waiting,
                ..
            } => {
                self.sources[source].standalone = threads;
                self.sources[source].standalone_waiting = waiting;
            }
            Update::Live {
                source,
                statuses,
                folders,
                sessions,
                unsaved,
                titles,
                error,
                ..
            } => {
                self.sources[source].live_checked = error.is_none();
                self.sources[source].live = if error.is_none() {
                    statuses
                } else {
                    BTreeMap::new()
                };
                // A failed poll says nothing about relocation. Keep the last observed
                // paths until a successful snapshot replaces them. live_checked
                // still prevents inferring a terminal identity from stale paths.
                if error.is_none() {
                    self.sources[source].live_folders = folders;
                }
                self.sources[source].live_sessions = if error.is_none() {
                    sessions
                } else {
                    BTreeMap::new()
                };
                self.sources[source].unsaved_live_sessions = if error.is_none() {
                    unsaved
                } else {
                    BTreeMap::new()
                };
                if error.is_none() {
                    self.sources[source].live_titles = titles;
                }
                self.sources[source].live_error = error;
            }
            Update::Ready {
                source, provider, ..
            } => self.sources[source].provider = Some(provider),
            Update::Page {
                source,
                sessions,
                warnings,
                ..
            } => {
                let state = &mut self.sources[source];
                state.warnings.extend(warnings);
                for session in sessions {
                    if state
                        .staging
                        .get(&session.key)
                        .is_none_or(|old| old.updated_at < session.updated_at)
                    {
                        state.staging.insert(session.key.clone(), session);
                    }
                }
            }
            Update::Finished { source, error, .. } => {
                let state = &mut self.sources[source];
                state.loading = false;
                state.error = error;
                if state.error.is_none() && state.warnings.is_empty() {
                    state.committed = std::mem::take(&mut state.staging);
                } else {
                    state.committed.append(&mut state.staging);
                }
            }
            Update::Folder { path, status, .. } => {
                self.folders.insert(path, status);
            }
            Update::Detail { key, value, .. } => {
                self.details.insert(key, *value);
            }
        }
        if rebuild_catalog {
            self.invalidate_catalog();
        } else if rebuild_views {
            self.invalidate_views();
        }
    }
}

pub struct Discovery {
    pub rx: mpsc::UnboundedReceiver<Update>,
    tx: mpsc::UnboundedSender<Update>,
    tasks: Vec<JoinHandle<()>>,
    checked: HashSet<PathBuf>,
    requested: HashSet<SessionKey>,
    folder_limit: Arc<Semaphore>,
    live_enabled: bool,
    startup_trace: Trace,
}
impl Default for Discovery {
    fn default() -> Self {
        Self::new()
    }
}
impl Discovery {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            rx,
            tx,
            tasks: Vec::new(),
            checked: HashSet::new(),
            requested: HashSet::new(),
            folder_limit: Arc::new(Semaphore::new(8)),
            live_enabled: false,
            startup_trace: Trace::default(),
        }
    }
    pub fn enable_live(&mut self) {
        self.live_enabled = true;
    }
    pub(crate) fn trace_startup(&mut self, trace: Trace) {
        self.startup_trace = trace;
    }
    pub fn refresh(&mut self, browser: &mut Browser) {
        self.restart_discovery(browser, None);
    }

    pub(crate) fn refresh_after_stop(&mut self, browser: &mut Browser, stopped: &[SessionKey]) {
        self.restart_discovery(browser, Some(stopped));
    }

    fn restart_discovery(&mut self, browser: &mut Browser, stopped: Option<&[SessionKey]>) {
        for task in self.tasks.drain(..) {
            task.abort();
        }
        self.checked.clear();
        self.requested.clear();
        browser.begin_refresh_after(stopped);
        let startup_trace = std::mem::take(&mut self.startup_trace);
        startup_trace.mark("discovery_started", Some(browser.specs.len()));
        let limit = Arc::new(Semaphore::new(4));
        for (source, spec) in browser.specs.clone().into_iter().enumerate() {
            if self.live_enabled {
                if let SourceSpec::Codex {
                    binary,
                    source: config,
                } = spec.clone()
                {
                    let tx = self.tx.clone();
                    let generation = browser.generation;
                    self.tasks.push(tokio::spawn(poll_standalone(
                        tx.clone(),
                        generation,
                        source,
                        binary.clone(),
                        config.clone(),
                    )));
                    self.tasks.push(tokio::spawn(poll_live(
                        tx, generation, source, binary, config,
                    )));
                }
            }
            let tx = self.tx.clone();
            let generation = browser.generation;
            let limit = limit.clone();
            let trace = startup_trace.for_source(source);
            let discovery_span = trace.span("source_discovery");
            self.tasks.push(tokio::spawn(async move {
                let _permit = limit
                    .acquire_owned()
                    .await
                    .expect("discovery semaphore open");
                trace.mark("source_slot_acquired", None);
                let mut count = 0;
                let mut warned = false;
                let result = async {
                    let provider = Arc::new(spec.open_with_trace(trace.clone()).await?);
                    trace.mark("source_ready_queued", None);
                    let _ = tx.send(Update::Ready {
                        generation,
                        source,
                        provider: provider.clone(),
                    });
                    let mut cursor = None;
                    let mut seen = HashSet::new();
                    loop {
                        let page = provider.page(cursor).await?;
                        count += page.sessions.len();
                        warned |= !page.warnings.is_empty();
                        trace.mark("source_page_queued", Some(page.sessions.len()));
                        if tx
                            .send(Update::Page {
                                generation,
                                source,
                                sessions: page.sessions,
                                warnings: page.warnings,
                            })
                            .is_err()
                        {
                            return Ok::<(), String>(());
                        }
                        match page.next {
                            None => break,
                            Some(next) => {
                                if !seen.insert(next.0.clone()) {
                                    return Err("provider repeated pagination cursor".into());
                                }
                                cursor = Some(next);
                            }
                        }
                    }
                    Ok(())
                }
                .await;
                discovery_span.finish(
                    if result.is_err() {
                        "error"
                    } else if warned {
                        "incomplete"
                    } else {
                        "ok"
                    },
                    Some(count),
                );
                let _ = tx.send(Update::Finished {
                    generation,
                    source,
                    error: result.err(),
                });
            }));
        }
    }
    pub fn check_folders(&mut self, browser: &Browser) {
        self.tasks.retain(|t| !t.is_finished());
        for path in browser
            .catalog()
            .iter()
            .filter_map(|s| s.cwd.clone())
            .chain(
                browser
                    .unsaved_live_sessions()
                    .filter_map(|s| s.cwd.clone()),
            )
            .filter(|p| p.is_absolute())
        {
            if !self.checked.insert(path.clone()) {
                continue;
            }
            let tx = self.tx.clone();
            let generation = browser.generation;
            let limit = self.folder_limit.clone();
            self.tasks.push(tokio::spawn(async move {
                let permit = limit.acquire_owned().await.expect("folder semaphore open");
                let result = tokio::task::spawn_blocking(move || {
                    // Keep the permit in the blocking task even if the waiter is cancelled.
                    let _permit = permit;
                    let status = classify_folder(Some(&path));
                    (path, status)
                })
                .await;
                if let Ok((path, status)) = result {
                    let _ = tx.send(Update::Folder {
                        generation,
                        path,
                        status,
                    });
                }
            }));
        }
    }
    pub fn detail(&mut self, browser: &Browser) {
        if let Some(key) = browser.selected.as_ref() {
            self.detail_for(browser, key);
        }
    }

    pub(crate) fn detail_for(&mut self, browser: &Browser, key: &SessionKey) {
        if self.requested.contains(key) {
            return;
        }
        let owner = browser
            .sources
            .iter()
            .find(|s| s.committed.contains_key(key) || s.staging.contains_key(key));
        // Wait for this source's discovery so a detail request cannot delay its pagination.
        let Some(provider) = owner
            .filter(|s| !s.loading)
            .and_then(|s| s.provider.clone())
        else {
            return;
        };
        let key = key.clone();
        self.requested.insert(key.clone());
        let tx = self.tx.clone();
        let generation = browser.generation;
        self.tasks.push(tokio::spawn(async move {
            let value = provider.read(&key).await;
            let _ = tx.send(Update::Detail {
                generation,
                key,
                value: Box::new(value),
            });
        }));
    }
    pub async fn close(&mut self, browser: &mut Browser) {
        for task in self.tasks.drain(..) {
            task.abort();
            let _ = task.await;
        }
        let mut closing = tokio::task::JoinSet::new();
        for source in &mut browser.sources {
            if let Some(provider) = source.provider.take() {
                closing.spawn(async move {
                    provider.close().await;
                });
            }
        }
        while closing.join_next().await.is_some() {}
    }
}

async fn poll_live(
    tx: mpsc::UnboundedSender<Update>,
    generation: u64,
    source: usize,
    binary: PathBuf,
    config: SourceConfig,
) {
    use crate::providers::codex_live::{LiveClient, LiveSession};
    type Snapshot = Result<Vec<(SessionKey, LiveSession)>, String>;
    let mut channel = Channel::new("live", (&binary, &config.home, &config.id));
    let mut client = None;
    loop {
        let poll_started = Instant::now();
        let result = match channel.poll::<Snapshot>(Duration::from_secs(8)) {
            Role::Waiting => {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            Role::Snapshot(snapshot) => {
                client = None;
                snapshot
            }
            Role::Owner | Role::Local => {
                let result: Snapshot = async {
                    if client.is_none() {
                        client = Some(LiveClient::connect(&binary, config.clone()).await?);
                    }
                    Ok(client
                        .as_mut()
                        .unwrap()
                        .session_snapshot()
                        .await?
                        .into_iter()
                        .collect())
                }
                .await;
                channel.publish(&result);
                result
            }
        };
        let mut statuses = BTreeMap::new();
        let mut folders = BTreeMap::new();
        let mut sessions = BTreeMap::new();
        let mut unsaved = BTreeMap::new();
        let mut titles = BTreeMap::new();
        let error = match result {
            Ok(snapshot) => {
                for (key, thread) in snapshot {
                    if let Some(title) = thread.title {
                        titles.insert(key.clone(), title);
                    }
                    if let Some(summary) = thread.summary {
                        sessions.insert(key.clone(), summary);
                    }
                    if let Some(session) = thread.unsaved {
                        unsaved.insert(key.clone(), session);
                    }
                    if let Some(folder) = thread.cwd.filter(|path| path.is_absolute()) {
                        folders.insert(key.clone(), folder);
                    }
                    statuses.insert(key, thread.status);
                }
                None
            }
            Err(error) => {
                client = None;
                Some(error)
            }
        };
        let delay = if error.is_some() { 5 } else { 2 };
        if tx
            .send(Update::Live {
                generation,
                source,
                poll_started,
                statuses,
                folders,
                sessions,
                unsaved,
                titles,
                error,
            })
            .is_err()
        {
            return;
        }
        tokio::time::sleep(Duration::from_secs(delay)).await;
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StandaloneSnapshot {
    threads: Vec<(SessionKey, (RuntimeStatus, Option<SessionSummary>))>,
    waiting: Vec<(SessionKey, NativeWaiting)>,
}

async fn poll_standalone(
    tx: mpsc::UnboundedSender<Update>,
    generation: u64,
    source: usize,
    binary: PathBuf,
    config: SourceConfig,
) {
    let mut channel = Channel::new("standalone", (&binary, &config.home, &config.id));
    let mut metadata = BTreeMap::<SessionKey, SessionSummary>::new();
    let mut waiting = BTreeMap::<SessionKey, NativeWaiting>::new();
    let mut rollouts = crate::providers::codex_standalone::Rollouts::default();
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(2));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let poll_started = Instant::now();
        match channel.poll::<StandaloneSnapshot>(Duration::from_secs(6)) {
            Role::Waiting => {
                interval.reset_after(Duration::from_millis(200));
                continue;
            }
            Role::Snapshot(snapshot) => {
                waiting = snapshot.waiting.into_iter().collect();
                if tx
                    .send(Update::StandaloneLive {
                        generation,
                        source,
                        poll_started,
                        threads: snapshot.threads.into_iter().collect(),
                        waiting: waiting.clone(),
                    })
                    .is_err()
                {
                    return;
                }
                continue;
            }
            Role::Owner | Role::Local => {}
        }
        let first_observed_ns = crate::inline_terminal::monotonic_ns();
        let config_for_scan = config.clone();
        let (observations, next_rollouts) =
            tokio::task::spawn_blocking(move || (rollouts.snapshot(&config_for_scan), rollouts))
                .await
                .unwrap_or_default();
        rollouts = next_rollouts;
        metadata.retain(|key, _| observations.contains_key(key));
        let pending: Vec<_> = observations
            .keys()
            .filter(|key| !metadata.contains_key(*key))
            .collect();
        if !pending.is_empty() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(1), async {
                let Ok(provider) = CodexProvider::connect(&binary, config.clone()).await else {
                    return;
                };
                for key in pending {
                    if let Ok(Some(summary)) = provider.read(key).await {
                        metadata.insert(key.clone(), summary);
                    }
                }
            })
            .await;
        }
        let mut next_waiting = BTreeMap::new();
        let threads = observations
            .into_iter()
            .map(|(key, observation)| {
                if let Some(call_id) = observation.request_id {
                    let event = waiting
                        .remove(&key)
                        .filter(|event| event.call_id == call_id)
                        .unwrap_or(NativeWaiting {
                            call_id,
                            first_observed_ns,
                        });
                    next_waiting.insert(key.clone(), event);
                }
                let summary = metadata.get(&key).cloned();
                (key, (observation.status, summary))
            })
            .collect();
        waiting = next_waiting;
        let snapshot = StandaloneSnapshot {
            threads,
            waiting: waiting
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        };
        channel.publish(&snapshot);
        if tx
            .send(Update::StandaloneLive {
                generation,
                source,
                poll_started,
                threads: snapshot.threads.into_iter().collect(),
                waiting: waiting.clone(),
            })
            .is_err()
        {
            return;
        }
    }
}
impl Drop for Discovery {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

pub fn safe_text(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            if c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}
