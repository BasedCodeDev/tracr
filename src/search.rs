//! On-demand, memory-only conversation search. Provider histories never enter metadata.
use crate::{browser::Browser, domain::SessionSummary, providers::ProviderError};
use serde_json::Value;
use std::{collections::BTreeSet, path::Path, sync::Arc};
use tokio::{
    sync::{Semaphore, mpsc},
    task::JoinHandle,
};

#[derive(Clone, Copy)]
pub(crate) enum Scope<'a> {
    BrowserFocus,
    Folder(Option<&'a Path>),
    Group(&'a crate::browser::FolderFilter),
    Workspace(&'a crate::workspace::Workspace),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentKind {
    User,
    Plan,
    Final,
}
impl ContentKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::User => "You",
            Self::Plan => "Plan",
            Self::Final => "Final reply",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    pub turn_id: String,
    pub item_id: String,
    pub kind: ContentKind,
    pub text: String,
}
pub struct CachedContent {
    pub session: SessionSummary,
    pub content: Result<Vec<Content>, String>,
    pub(crate) searchable: String,
}
impl CachedContent {
    pub fn new(session: SessionSummary, content: Result<Vec<Content>, String>) -> Self {
        let searchable = content
            .as_ref()
            .map(|items| {
                items
                    .iter()
                    .map(|item| item.text.to_lowercase())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        Self {
            session,
            content,
            searchable,
        }
    }
}

// Live titles and activity metadata can change between polls without changing history.
fn same_history(a: &SessionSummary, b: &SessionSummary) -> bool {
    a.key == b.key
        && ((a.created_at == b.created_at && a.updated_at == b.updated_at)
        // Codex can stamp both times with the poll time for a live thread
        // without saved turns. Neither timestamp then identifies a new turn.
        || (a.key.provider.0 == "codex" && a.created_at == a.updated_at && b.created_at == b.updated_at))
}

impl CachedContent {
    pub(crate) fn current_for(&self, session: &SessionSummary) -> bool {
        same_history(&self.session, session)
    }
}

pub(crate) fn extract_turns(value: &Value) -> Result<Vec<Content>, ProviderError> {
    let turns = value
        .as_array()
        .ok_or_else(|| ProviderError::InvalidData("Missing history turns".into()))?;
    let mut result = Vec::new();
    for turn in turns {
        let items = turn["items"]
            .as_array()
            .ok_or_else(|| ProviderError::InvalidData("Missing turn items".into()))?;
        let has_final = items
            .iter()
            .any(|i| i["type"] == "agentMessage" && i["phase"] == "final_answer");
        let legacy_final = if !has_final && turn["status"] == "completed" {
            items
                .iter()
                .rposition(|i| i["type"] == "agentMessage" && i["phase"].is_null())
        } else {
            None
        };
        let mut plans = BTreeSet::new();
        // Explicit plans are authoritative and take precedence over legacy markup.
        for item in items.iter().filter(|i| i["type"] == "plan") {
            if let Some(text) = item["text"].as_str().filter(|s| !s.trim().is_empty()) {
                if plans.insert(text.trim().to_owned()) {
                    result.push(record(turn, item, ContentKind::Plan, text.trim().into()));
                }
            }
        }
        for (index, item) in items.iter().enumerate() {
            if item["type"] == "userMessage" {
                let text = item["content"]
                    .as_array()
                    .map(|parts| {
                        parts
                            .iter()
                            .filter(|p| p["type"] == "text")
                            .filter_map(|p| p["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                if !text.is_empty() {
                    result.push(record(turn, item, ContentKind::User, text));
                }
            } else if item["type"] == "agentMessage" {
                let text = item["text"].as_str().unwrap_or_default();
                let mut remainder = text.to_owned();
                while let Some(start) = remainder.find("<proposed_plan>") {
                    let after = start + "<proposed_plan>".len();
                    let Some(length) = remainder[after..].find("</proposed_plan>") else {
                        break;
                    };
                    let plan = remainder[after..after + length].trim();
                    if !plan.is_empty() && plans.insert(plan.to_owned()) {
                        result.push(record(turn, item, ContentKind::Plan, plan.into()));
                    }
                    remainder.replace_range(start..after + length + "</proposed_plan>".len(), "");
                }
                if (item["phase"] == "final_answer" || legacy_final == Some(index))
                    && !remainder.trim().is_empty()
                {
                    // Some versions repeat an explicit plan as the entire final answer.
                    if !plans.contains(remainder.trim()) {
                        result.push(record(turn, item, ContentKind::Final, remainder));
                    }
                }
            }
        }
    }
    Ok(result)
}
fn record(turn: &Value, item: &Value, kind: ContentKind, text: String) -> Content {
    Content {
        turn_id: turn["id"].as_str().unwrap_or_default().into(),
        item_id: item["id"].as_str().unwrap_or_default().into(),
        kind,
        text,
    }
}

pub fn excerpt(browser: &Browser, session: &SessionSummary, query: &str) -> Option<String> {
    if !browser.deep_search || query.trim().is_empty() {
        return None;
    }
    let cached = browser
        .search_cache
        .get(&session.key)
        .filter(|c| c.current_for(session))?;
    let terms: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
    for item in cached.content.as_ref().ok()? {
        let chars: Vec<char> = item.text.chars().collect();
        // Map a lowercase byte match back to original character coordinates.
        let lowercase = item.text.to_lowercase();
        let byte_index = terms.iter().filter_map(|term| lowercase.find(term)).min();
        let mut offset = 0;
        let index = byte_index.and_then(|target| {
            chars.iter().enumerate().find_map(|(i, c)| {
                offset += c.to_lowercase().map(char::len_utf8).sum::<usize>();
                (offset > target).then_some(i)
            })
        });
        if let Some(index) = index {
            let start = index.saturating_sub(35);
            let text: String = chars
                .iter()
                .skip(start)
                .take(150)
                .map(|c| if c.is_whitespace() { ' ' } else { *c })
                .collect();
            return Some(format!(
                "{}: {}{}{}",
                item.kind.label(),
                if start > 0 { "…" } else { "" },
                crate::browser::safe_text(&text),
                if chars.len() > start + 150 { "…" } else { "" }
            ));
        }
    }
    None
}

struct Completion {
    epoch: u64,
    cached: CachedContent,
}
#[derive(PartialEq, Eq)]
enum CandidateScope {
    Focus(Option<std::path::PathBuf>),
    Folder(Option<std::path::PathBuf>),
    Group(crate::browser::FolderFilter),
    Workspace(crate::workspace::Workspace),
}

pub struct Search {
    scope: Option<(u64, bool, CandidateScope)>,
    generation: u64,
    epoch: u64,
    candidates: Vec<SessionSummary>,
    tasks: Vec<JoinHandle<()>>,
    tx: mpsc::Sender<Completion>,
    rx: mpsc::Receiver<Completion>,
}
impl Default for Search {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel(16);
        Self {
            scope: None,
            generation: 0,
            epoch: 0,
            candidates: Vec::new(),
            tasks: Vec::new(),
            tx,
            rx,
        }
    }
}
impl Search {
    pub fn tick(&mut self, browser: &mut Browser, active: bool) -> bool {
        self.tick_scoped(browser, active, Scope::BrowserFocus)
    }

    pub(crate) fn tick_scoped(
        &mut self,
        browser: &mut Browser,
        active: bool,
        scope: Scope<'_>,
    ) -> bool {
        let ready = active && !browser.loading();
        let key = (ready && browser.view_cache_enabled()).then(|| {
            let target = match scope {
                Scope::BrowserFocus => CandidateScope::Focus(browser.focus_root.clone()),
                Scope::Folder(path) => CandidateScope::Folder(path.map(Path::to_owned)),
                Scope::Group(group) => CandidateScope::Group(group.clone()),
                Scope::Workspace(workspace) => CandidateScope::Workspace(workspace.clone()),
            };
            (browser.view_revision, browser.include_archived, target)
        });
        if key.is_some() && self.scope == key && self.generation == browser.generation {
            return self.drain(browser);
        }
        self.scope = key;
        let mut candidates = if ready {
            browser.search_results_in("", scope)
        } else {
            Vec::new()
        };
        let mut changed = false;
        candidates.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        if self.generation != browser.generation
            || candidates.len() != self.candidates.len()
            || !candidates
                .iter()
                .zip(&self.candidates)
                .all(|(a, b)| same_history(a, b))
        {
            self.cancel();
            self.generation = browser.generation;
            self.candidates = candidates;
            let limit = Arc::new(Semaphore::new(4));
            for (source, spec) in browser.sources.iter().zip(&browser.specs) {
                // Inventory must be ready before deciding which source owns a session.
                if source.loading {
                    continue;
                }
                let wanted: Vec<_> = self
                    .candidates
                    .iter()
                    .filter(|s| source.contains(&s.key))
                    .filter(|s| {
                        browser
                            .search_cache
                            .get(&s.key)
                            .is_none_or(|c| !c.current_for(s))
                    })
                    .cloned()
                    .collect();
                if wanted.is_empty() {
                    continue;
                }
                let spec = spec.clone();
                let tx = self.tx.clone();
                let epoch = self.epoch;
                let limit = limit.clone();
                self.tasks.push(tokio::spawn(async move {
                    let Ok(_permit) = limit.acquire_owned().await else {
                        return;
                    };
                    let mut provider = spec.open().await;
                    for session in wanted {
                        let content = match &provider {
                            Ok(p) => p.search_content(&session.key).await,
                            Err(e) => Err(e.clone()),
                        };
                        let failed = content.is_err();
                        if tx
                            .send(Completion {
                                epoch,
                                cached: CachedContent::new(session, content),
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                        if failed {
                            // A failed RPC retires its connection; later sessions may still be readable.
                            if let Ok(p) = &provider {
                                p.close().await;
                            }
                            provider = spec.open().await;
                        }
                    }
                    if let Ok(p) = provider {
                        p.close().await;
                    }
                }));
            }
            changed = true;
        }
        self.drain(browser) || changed
    }

    fn drain(&mut self, browser: &mut Browser) -> bool {
        let mut changed = false;
        while let Ok(update) = self.rx.try_recv() {
            if update.epoch == self.epoch {
                browser
                    .search_cache
                    .insert(update.cached.session.key.clone(), update.cached);
                changed = true;
            }
        }
        changed
    }
    fn cancel(&mut self) {
        self.epoch += 1;
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}
impl Drop for Search {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub fn pending(browser: &Browser) -> bool {
    pending_in(browser, Scope::BrowserFocus)
}

pub(crate) fn pending_in(browser: &Browser, scope: Scope<'_>) -> bool {
    browser.search_results_in("", scope).iter().any(|s| {
        browser
            .search_cache
            .get(&s.key)
            .is_none_or(|c| !c.current_for(s))
    })
}

pub fn progress(browser: &Browser) -> String {
    progress_in(browser, Scope::BrowserFocus)
}

pub(crate) fn progress_in(browser: &Browser, scope: Scope<'_>) -> String {
    let sessions = browser.search_results_in("", scope);
    let mut done = 0;
    let mut errors = 0;
    for session in &sessions {
        // Report the last completed check while a newer revision is being read.
        // Its replacement updates the outcome atomically; refresh clears both.
        if let Some(cached) = browser
            .search_cache
            .get(&session.key)
            .filter(|c| c.session.created_at == session.created_at || c.current_for(session))
        {
            done += 1;
            if cached.content.is_err() {
                errors += 1;
            }
        }
    }
    let suffix = if errors > 0 {
        format!(" · {errors} unavailable")
    } else {
        String::new()
    };
    format!("Content: {done}/{} checked{suffix}", sessions.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        browser::{SourceSpec, Update},
        domain::{ProviderId, SessionKey, SourceId},
    };
    use serde_json::json;

    fn session(id: &str, path: &str) -> SessionSummary {
        SessionSummary {
            key: SessionKey {
                provider: ProviderId("codex".into()),
                source_id: SourceId("test".into()),
                native_id: id.into(),
            },
            title: "Unrelated title".into(),
            cwd: Some(path.into()),
            created_at: 1,
            updated_at: 2,
            archived: false,
            can_accept_direct_input: None,
            source_kind: None,
            attached_to_thread_id: None,
            subagent: None,
            git: None,
        }
    }
    fn browser(sessions: Vec<SessionSummary>) -> Browser {
        let mut browser = Browser::new(vec![SourceSpec::Fixture("unused".into())]);
        browser.apply(Update::Page {
            generation: 0,
            source: 0,
            sessions,
            warnings: vec![],
        });
        browser
    }
    fn cache(browser: &mut Browser, session: &SessionSummary, text: &str) {
        browser.search_cache.insert(
            session.key.clone(),
            CachedContent {
                searchable: text.to_lowercase(),
                session: session.clone(),
                content: Ok(vec![Content {
                    turn_id: "turn".into(),
                    item_id: "item".into(),
                    kind: ContentKind::User,
                    text: text.into(),
                }]),
            },
        );
    }
    #[test]
    fn extracts_only_requested_content_and_deduplicates_plans() {
        let content = extract_turns(&json!([{"id":"t", "status":"completed", "items":[
            {"id":"u", "type":"userMessage", "content":[{"type":"text","text":"AltTab"},{"type":"image","url":"excluded"}]},
            {"type":"reasoning","text":"excluded"},
            {"type":"commandExecution","aggregatedOutput":"excluded"},
            {"type":"agentMessage","phase":"commentary","text":"excluded"},
            {"type":"agentMessage","phase":"partial_answer","text":"excluded"},
            {"id":"p","type":"plan","text":"Forward keys"},
            {"id":"a","type":"agentMessage","phase":"final_answer","text":"<proposed_plan>Forward keys</proposed_plan>Use Ninja One"}
        ]}])).unwrap();
        assert_eq!(content.len(), 3);
        assert_eq!(
            content
                .iter()
                .filter(|c| c.kind == ContentKind::Plan)
                .count(),
            1
        );
        assert!(content.iter().all(|c| !c.text.contains("excluded")));
        assert!(
            content
                .iter()
                .any(|c| c.item_id == "a" && c.text == "Use Ninja One")
        );
        assert!(extract_turns(&Value::Null).is_err());
    }
    #[test]
    fn legacy_final_requires_completed_turn_and_missing_phase() {
        let items = json!([
            {"type":"agentMessage","text":"preamble"},
            {"type":"agentMessage","text":"outcome"},
            {"type":"agentMessage","phase":"commentary","text":"progress"}
        ]);
        let content = extract_turns(&json!([{"status":"completed","items":items}])).unwrap();
        assert_eq!(content.len(), 1);
        assert_eq!(content[0].text, "outcome");
        assert!(
            extract_turns(&json!([{"status":"inProgress","items":items}]))
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn deep_search_respects_scope_archives_identity_and_freshness() {
        let a = session("same", "/sysadmin");
        let mut b = session("same", "/elsewhere");
        b.key.source_id = SourceId("other".into());
        let mut archived = session("archived", "/sysadmin/child");
        archived.archived = true;
        let mut browser = browser(vec![a.clone(), b.clone(), archived.clone()]);
        for s in [&a, &b, &archived] {
            cache(&mut browser, s, "Forward AltTab into Ninja One");
        }
        assert!(browser.search_results("alttab ninja").is_empty());
        browser.deep_search = true;
        assert_eq!(browser.search_results("alttab ninja").len(), 2);
        browser.focus_root = Some("/sysadmin".into());
        assert_eq!(browser.search_results("alttab ninja").len(), 1);
        browser.include_archived = true;
        assert_eq!(browser.search_results("alttab ninja").len(), 2);
        browser
            .search_cache
            .get_mut(&a.key)
            .unwrap()
            .session
            .updated_at = 1;
        assert_eq!(browser.search_results("alttab ninja").len(), 1);
        browser.begin_refresh();
        assert!(browser.search_cache.is_empty());
    }
    #[test]
    fn progress_keeps_the_previous_outcome_during_revalidation() {
        let s = session("unavailable", "/project");
        let mut browser = browser(vec![s.clone()]);
        let mut previous = s.clone();
        previous.title = "Earlier title".into();
        let mut cached = CachedContent::new(previous, Err("unavailable".into()));
        assert!(cached.current_for(&s));
        cached.session.updated_at -= 1;
        assert!(!cached.current_for(&s));
        browser.search_cache.insert(s.key.clone(), cached);
        assert!(pending(&browser));
        assert_eq!(progress(&browser), "Content: 1/1 checked · 1 unavailable");
        cache(&mut browser, &s, "readable");
        assert!(!pending(&browser));
        assert_eq!(progress(&browser), "Content: 1/1 checked");
    }

    #[test]
    fn terms_can_span_messages_and_metadata_and_excerpt_is_safe() {
        let a = session("id", "/sysadmin");
        let mut browser = browser(vec![a.clone()]);
        cache(&mut browser, &a, "İ Unicode \u{1b} AltTab");
        browser
            .search_cache
            .get_mut(&a.key)
            .unwrap()
            .content
            .as_mut()
            .unwrap()
            .push(Content {
                turn_id: "t".into(),
                item_id: "a".into(),
                kind: ContentKind::Final,
                text: "Ninja One".into(),
            });
        browser.deep_search = true;
        browser
            .search_cache
            .get_mut(&a.key)
            .unwrap()
            .searchable
            .push_str("\nninja one");
        assert_eq!(browser.search_results("sysadmin AltTab ninja").len(), 1);
        let snippet = excerpt(&browser, &a, "alttab").unwrap();
        assert!(snippet.starts_with("You:"));
        assert!(!snippet.contains('\u{1b}'));
        assert!(snippet.contains("AltTab"));
    }
    #[tokio::test]
    async fn polling_an_unavailable_thread_with_advancing_timestamps_keeps_progress_stable() {
        let mut browser = browser(vec![]);
        let mut search = Search::default();
        let mut row = session("live", "/project");
        for timestamp in [101, 103, 105] {
            row.created_at = timestamp;
            row.updated_at = timestamp;
            browser.apply(Update::StandaloneLive {
                generation: 0,
                source: 0,
                poll_started: std::time::Instant::now(),
                threads: [(
                    row.key.clone(),
                    (crate::domain::RuntimeStatus::Running, Some(row.clone())),
                )]
                .into(),
                waiting: Default::default(),
            });
            if timestamp == 101 {
                browser.search_cache.insert(
                    row.key.clone(),
                    CachedContent::new(row.clone(), Err("thread not loaded".into())),
                );
            }
            assert_eq!(search.tick(&mut browser, true), timestamp == 101);
            assert!(!pending(&browser));
            assert_eq!(progress(&browser), "Content: 1/1 checked · 1 unavailable");
        }
        let mut saved = row.clone();
        saved.updated_at += 1;
        assert!(!same_history(&row, &saved));
    }

    #[tokio::test]
    async fn scoped_deep_search_schedules_only_sessions_in_its_active_scope() {
        let exact = session("exact", "/project");
        let descendant = session("descendant", "/project/src");
        let external = session("external", "/project-other");
        let mut browser = browser(vec![exact.clone(), descendant.clone(), external.clone()]);
        browser.focus_root = Some("/elsewhere".into());
        let mut search = Search::default();

        let scope = Scope::Folder(Some(Path::new("/project")));
        assert!(search.tick_scoped(&mut browser, true, scope));
        let keys = |search: &Search| {
            search
                .candidates
                .iter()
                .map(|row| row.key.clone())
                .collect::<BTreeSet<_>>()
        };
        assert_eq!(
            keys(&search),
            BTreeSet::from([exact.key.clone(), descendant.key.clone()])
        );

        assert!(search.tick_scoped(&mut browser, true, Scope::Folder(Some(Path::new("/")))));
        assert_eq!(
            keys(&search),
            BTreeSet::from([exact.key, descendant.key, external.key])
        );
        assert!(search.tick_scoped(&mut browser, false, Scope::Folder(Some(Path::new("/")))));
        assert!(search.candidates.is_empty());
    }

    #[tokio::test]
    async fn directory_search_tracks_projected_worktrees_and_rejects_late_completions() {
        let main = session("main", "/projects/app");
        let checkout = session("linked", "/scratch/feature/src");
        let other = session("other", "/projects/other");
        let relative = session("relative", "unknown");
        let mut missing = session("missing", "");
        missing.cwd = None;
        let mut browser = browser(vec![
            main.clone(),
            checkout.clone(),
            other.clone(),
            relative,
            missing,
        ]);
        let worktree = |path: &str| crate::git::Worktree {
            path: path.into(),
            head: None,
            branch: None,
            bare: false,
            locked: false,
            branch_status: None,
            prunable: false,
        };
        browser.install_repository(crate::git::Repository {
            remote_name: Some("project".into()),
            common_dir: "/projects/app/.git".into(),
            git_dir: "/projects/app/.git".into(),
            worktrees: vec![worktree("/projects/app"), worktree("/scratch/feature")],
        });
        let mut search = Search::default();
        for (folder, count) in [
            ("/", 5),
            ("/projects/app", 2),
            ("/scratch/feature", 1),
            ("/scratch", 0),
            ("/projects/other", 1),
        ] {
            let scope = Scope::Folder(Some(Path::new(folder)));
            search.tick_scoped(&mut browser, true, scope);
            for query in ["", "Unrelated"] {
                assert_eq!(
                    browser.search_results_in(query, scope).len(),
                    count,
                    "{folder}"
                );
            }
            if folder == "/projects/app" {
                search
                    .tx
                    .send(Completion {
                        epoch: search.epoch,
                        cached: CachedContent::new(main.clone(), Ok(vec![])),
                    })
                    .await
                    .unwrap();
            }
        }
        assert_eq!(search.candidates, vec![other]);
        assert!(!browser.search_cache.contains_key(&main.key));
    }

    #[tokio::test]
    async fn cancelled_updates_cannot_repopulate_cache() {
        let a = session("id", "/sysadmin");
        let mut browser = browser(vec![a.clone()]);
        let mut search = Search::default();
        search
            .tx
            .send(Completion {
                epoch: 0,
                cached: CachedContent {
                    searchable: String::new(),
                    session: a,
                    content: Ok(vec![]),
                },
            })
            .await
            .unwrap();
        search.cancel();
        search.tick(&mut browser, false);
        assert!(browser.search_cache.is_empty());
    }
}
