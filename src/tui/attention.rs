use super::{View, open_session_terminal};
use crate::{
    browser::{Browser, Update},
    domain::{RuntimeStatus, SessionKey},
    git_discovery::Outcome,
    inline_terminal::{Manager, Session},
    providers::codex::{LatestTurn, TurnState, latest_turn},
};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

use tokio::task::JoinHandle;

const HISTORY_LIMIT: usize = 2;
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(6);
pub(super) const ENABLED_LABEL: &str = "Attention mode on";

#[derive(Default)]
pub struct Attention {
    sessions: BTreeMap<SessionKey, SessionAttention>,
    notice: Option<(Instant, &'static str)>,
    pub(super) enabled: bool,
    handoff: Option<Handoff>,
}

struct Handoff {
    terminal: u64,
    key: SessionKey,
    generation: u64,
    source: usize,
    submitted: Instant,
    confirmed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Priority {
    Waiting,
    Review,
}

#[derive(Default)]
enum Lookup {
    Queued(Instant),
    Checking(JoinHandle<Option<LatestTurn>>),
    #[default]
    Settled,
}

struct SessionAttention {
    status: RuntimeStatus,
    since: Instant,
    latest: Option<String>,
    ready_since: Option<Instant>,
    revised: bool,
    lookup: Lookup,
    can_retry: bool,
}

impl SessionAttention {
    fn new(now: Instant) -> Self {
        Self {
            status: RuntimeStatus::Unknown,
            since: now,
            latest: None,
            ready_since: None,
            revised: false,
            lookup: Lookup::Settled,
            can_retry: false,
        }
    }

    fn observe(&mut self, status: RuntimeStatus, now: Instant) {
        if self.status == status {
            return;
        }
        if !matches!(self.status, RuntimeStatus::Waiting { .. }) {
            self.since = now;
        }
        self.status = status;
        if status == RuntimeStatus::Idle {
            self.lookup = Lookup::Queued(now);
            self.can_retry = true;
        } else {
            if let Lookup::Checking(task) = std::mem::take(&mut self.lookup) {
                task.abort();
            }
            if matches!(
                status,
                RuntimeStatus::Running | RuntimeStatus::Waiting { .. }
            ) {
                self.revised = true;
                self.ready_since = None;
            }
        }
    }

    fn checked(&mut self, turn: Option<LatestTurn>, now: Instant) {
        self.lookup = Lookup::Settled;
        let retry = match turn {
            Some(turn) if turn.state != TurnState::InProgress => {
                let changed = self.latest.as_ref() != Some(&turn.id);
                let completed = turn.state == TurnState::Completed;
                if completed && (changed || !self.revised) {
                    if changed || self.ready_since.is_none() {
                        self.ready_since = Some(now);
                    }
                    self.revised = false;
                } else {
                    self.ready_since = None;
                }
                self.latest = Some(turn.id);
                completed && self.revised
            }
            _ => {
                self.ready_since = None;
                true
            }
        };
        if retry && self.can_retry {
            // Idle can arrive before the updated turn history.
            self.can_retry = false;
            self.lookup = Lookup::Queued(now + Duration::from_secs(1));
        }
    }

    fn rank(&self) -> Option<(Priority, Instant)> {
        match self.status {
            RuntimeStatus::Waiting { .. } => Some((Priority::Waiting, self.since)),
            RuntimeStatus::Idle if matches!(self.lookup, Lookup::Settled) => {
                self.ready_since.map(|since| (Priority::Review, since))
            }
            _ => None,
        }
    }
}

impl Drop for SessionAttention {
    fn drop(&mut self) {
        if let Lookup::Checking(task) = &self.lookup {
            task.abort();
        }
    }
}

impl Attention {
    pub(super) fn cancel_handoff(&mut self) -> bool {
        self.handoff.take().is_some()
    }

    pub(super) fn submitted(&mut self, browser: &Browser, terminals: &Manager) {
        if !self.enabled {
            return;
        }
        let Some((key, terminal)) = focused_codex(browser, terminals) else {
            return;
        };
        let Some((source, RuntimeStatus::Idle | RuntimeStatus::Waiting { .. })) =
            browser.live_status(key)
        else {
            return;
        };
        self.handoff = Some(Handoff {
            terminal: terminal.id,
            key: key.clone(),
            generation: browser.generation,
            source,
            submitted: Instant::now(),
            confirmed: false,
        });
    }

    pub(super) fn observe_live(&mut self, update: &Update) {
        let Some(handoff) = &mut self.handoff else {
            return;
        };
        if let Update::Live {
            generation,
            source,
            poll_started,
            statuses,
            error,
            ..
        } = update
            && *generation == handoff.generation
            && *source == handoff.source
        {
            match statuses.get(&handoff.key) {
                Some(
                    status @ (RuntimeStatus::Idle
                    | RuntimeStatus::Waiting { .. }
                    | RuntimeStatus::Running),
                ) if error.is_none() => {
                    if *poll_started > handoff.submitted {
                        handoff.confirmed = *status == RuntimeStatus::Running;
                    }
                }
                _ => self.handoff = None,
            }
        }
    }

    pub(super) fn handoff_ready(
        &mut self,
        browser: &Browser,
        terminals: &Manager,
        interactive: bool,
    ) -> bool {
        let Some(handoff) = &self.handoff else {
            return false;
        };
        if !interactive
            || browser.generation != handoff.generation
            || handoff.submitted.elapsed() >= HANDOFF_TIMEOUT
            || !focused_codex(browser, terminals).is_some_and(|(key, terminal)| {
                terminal.id == handoff.terminal && *key == handoff.key
            })
        {
            self.handoff = None;
            return false;
        }
        handoff.confirmed
    }

    pub(super) async fn update(&mut self, browser: &Browser, terminals: &Manager) {
        let now = Instant::now();
        let observed: BTreeMap<_, _> = codex_terminals(browser, terminals)
            .map(|(key, terminal)| {
                let status = browser.runtime_status(key);
                let status = if status == RuntimeStatus::Idle && !eligible(browser, key, terminal) {
                    RuntimeStatus::Unknown
                } else {
                    status
                };
                (key.clone(), status)
            })
            .collect();
        self.sessions.retain(|key, _| observed.contains_key(key));
        for (key, status) in observed {
            self.sessions
                .entry(key)
                .or_insert_with(|| SessionAttention::new(now))
                .observe(status, now);
        }

        let mut running = 0;
        for session in self.sessions.values_mut() {
            if let Lookup::Checking(task) = &mut session.lookup {
                if task.is_finished() {
                    let turn = task.await.ok().flatten();
                    session.checked(turn, now);
                } else {
                    running += 1;
                }
            }
        }
        for (key, session) in &mut self.sessions {
            if running >= HISTORY_LIMIT {
                break;
            }
            if !matches!(session.lookup, Lookup::Queued(after) if after <= now) {
                continue;
            }
            let source = browser
                .specs
                .iter()
                .find(|spec| spec.creation_source_id() == Some(&key.source_id));
            if let Some(crate::browser::SourceSpec::Codex { binary, source }) = source {
                let (binary, source, thread) =
                    (binary.clone(), source.clone(), key.native_id.clone());
                session.lookup = Lookup::Checking(tokio::spawn(async move {
                    latest_turn(&binary, &source, &thread).await
                }));
                running += 1;
            } else {
                session.lookup = Lookup::Settled;
                session.ready_since = None;
            }
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.notice.map(|(deadline, _)| deadline)
    }

    pub(super) fn notice(&self) -> Option<&'static str> {
        self.notice
            .filter(|(deadline, _)| Instant::now() < *deadline)
            .map(|(_, message)| message)
    }
}

fn focused_codex<'a>(
    browser: &'a Browser,
    terminals: &'a Manager,
) -> Option<(&'a SessionKey, &'a Session)> {
    let id = terminals.active?;
    codex_terminals(browser, terminals)
        .find(|(_, terminal)| terminal.id == id && terminal.writable())
}

fn codex_terminals<'a>(
    browser: &'a Browser,
    terminals: &'a Manager,
) -> impl Iterator<Item = (&'a SessionKey, &'a Session)> {
    terminals.open_terminals().filter_map(|terminal| {
        let key = terminals.context_key(terminal, browser)?;
        (!terminal.is_closing() && key.provider.0 == "codex").then_some((key, terminal))
    })
}

fn eligible(browser: &Browser, key: &SessionKey, terminal: &Session) -> bool {
    browser
        .session_record(key)
        .is_some_and(|session| !session.archived)
        && linked_root(browser, &terminal.folder).is_some()
}

fn eligible_terminals<'a>(
    browser: &'a Browser,
    terminals: &'a Manager,
) -> impl Iterator<Item = (&'a SessionKey, &'a Session)> {
    codex_terminals(browser, terminals).filter(|(key, terminal)| eligible(browser, key, terminal))
}

fn linked_root<'a>(browser: &'a Browser, folder: &Path) -> Option<&'a Path> {
    match browser.ownership.get(folder)?.effective()? {
        Outcome::Repository {
            repository,
            root: Some(root),
        } if repository.git_dir != repository.common_dir => Some(root),
        _ => None,
    }
}

fn available_worktree(browser: &Browser, folder: &Path) -> bool {
    linked_root(browser, folder).is_some_and(|root| folder.is_dir() && root.join(".git").is_file())
}

pub(super) fn toggle(browser: &mut Browser, view: &mut View) {
    view.attention.enabled = !view.attention.enabled;
    view.attention.notice = None;
    view.attention.cancel_handoff();
    if view.attention.enabled {
        next(browser, view);
    }
}

pub(super) fn next(browser: &mut Browser, view: &mut View) {
    let (targets, checking) = {
        let terminals = view.terminals.borrow();
        let current = terminals
            .open_terminals()
            .find(|terminal| Some(terminal.id) == terminals.active)
            .and_then(|terminal| terminals.context_key(terminal, browser));
        let mut targets = Vec::new();
        let mut checking = false;
        for (key, terminal) in eligible_terminals(browser, &terminals) {
            if Some(terminal.id) == terminals.active
                || Some(key) == current
                || !available_worktree(browser, &terminal.folder)
            {
                continue;
            }
            let status = browser.runtime_status(key);
            if let Some(session) = view.attention.sessions.get(key) {
                if session.status != status {
                    continue;
                }
                if let Some((priority, since)) = session.rank() {
                    targets.push((priority, since, key.clone(), terminal.id));
                }
                checking |=
                    status == RuntimeStatus::Idle && !matches!(session.lookup, Lookup::Settled);
            } else if status == RuntimeStatus::Idle {
                checking = true;
            }
        }
        targets.sort_unstable();
        (targets, checking)
    };

    let attempted = !targets.is_empty();
    for (priority, _, key, id) in targets {
        open_session_terminal(browser, view, id);
        if view.terminals.borrow().active == Some(id) {
            view.attention.notice = None;
            if priority == Priority::Review
                && let Some(owner) = view.checkout_preview_owner(browser)
                && owner.key.as_ref() == Some(&key)
            {
                view.checkout_preview.start_approved(owner);
            }
            return;
        }
        // Attachment errors belong to the attempted target. Try the next one.
        view.terminals.borrow_mut().input_error.take();
    }

    let message = if attempted {
        "Could not open a session that needs attention"
    } else if checking {
        "Checking for completed work…"
    } else {
        "No other sessions waiting or ready for review"
    };
    view.attention.notice = Some((Instant::now() + Duration::from_secs(2), message));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_requires_a_fresh_running_snapshot_for_the_submitted_conversation() {
        let key = SessionKey {
            source_id: crate::domain::SourceId("source".into()),
            provider: crate::domain::ProviderId("codex".into()),
            native_id: "thread".into(),
        };
        let submitted = Instant::now();
        let mut attention = Attention {
            enabled: true,
            handoff: Some(Handoff {
                terminal: 1,
                key: key.clone(),
                generation: 2,
                source: 3,
                submitted,
                confirmed: false,
            }),
            ..Attention::default()
        };
        let snapshot =
            |generation, source, poll_started, status: Option<RuntimeStatus>, error| Update::Live {
                generation,
                source,
                poll_started,
                statuses: status
                    .into_iter()
                    .map(|status| (key.clone(), status))
                    .collect(),
                folders: Default::default(),
                sessions: Default::default(),
                unsaved: Default::default(),
                titles: Default::default(),
                error,
            };
        let running = Some(RuntimeStatus::Running);
        let fresh = submitted + Duration::from_millis(1);
        attention.observe_live(&snapshot(2, 3, submitted, running, None));
        attention.observe_live(&snapshot(1, 3, fresh, running, None));
        attention.observe_live(&snapshot(2, 4, fresh, running, None));
        assert!(!attention.handoff.as_ref().unwrap().confirmed);
        attention.observe_live(&snapshot(2, 3, fresh, running, None));
        assert!(attention.handoff.as_ref().unwrap().confirmed);
        attention.observe_live(&snapshot(2, 3, fresh, Some(RuntimeStatus::Idle), None));
        assert!(!attention.handoff.as_ref().unwrap().confirmed);
        attention.observe_live(&snapshot(2, 3, fresh, None, None));
        assert!(attention.handoff.is_none());
    }

    fn turn(id: &str, state: TurnState) -> Option<LatestTurn> {
        Some(LatestTurn {
            id: id.into(),
            state,
        })
    }

    #[test]
    fn waiting_precedes_review_and_tracks_the_first_observed_wait() {
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        let approval = RuntimeStatus::Waiting {
            approval: true,
            input: false,
        };
        let input = RuntimeStatus::Waiting {
            approval: false,
            input: true,
        };
        let mut waiting = SessionAttention::new(start);
        waiting.observe(approval, later);
        waiting.observe(input, later + Duration::from_secs(1));
        assert_eq!(waiting.rank(), Some((Priority::Waiting, later)));

        let mut review = SessionAttention::new(start);
        review.observe(RuntimeStatus::Idle, start);
        review.checked(turn("completed-earlier", TurnState::Completed), start);
        assert_eq!(review.rank(), Some((Priority::Review, start)));
        assert!(waiting.rank() < review.rank());

        waiting.observe(RuntimeStatus::Running, later);
        assert!(waiting.rank().is_none());
        waiting.observe(input, later + Duration::from_secs(1));
        assert_eq!(
            waiting.rank(),
            Some((Priority::Waiting, later + Duration::from_secs(1)))
        );
    }

    #[test]
    fn revisions_need_a_different_completed_latest_turn() {
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        let mut session = SessionAttention::new(start);
        session.observe(RuntimeStatus::Idle, start);
        session.checked(turn("first", TurnState::Completed), start);
        assert_eq!(session.rank(), Some((Priority::Review, start)));

        session.observe(RuntimeStatus::Unknown, later);
        assert!(session.rank().is_none());
        session.observe(RuntimeStatus::Idle, later);
        assert!(session.rank().is_none());
        session.checked(turn("first", TurnState::Completed), later);
        assert_eq!(session.rank(), Some((Priority::Review, start)));

        session.observe(RuntimeStatus::Running, later);
        session.observe(RuntimeStatus::Idle, later);
        session.checked(turn("first", TurnState::Completed), later);
        assert!(session.rank().is_none());
        assert!(matches!(session.lookup, Lookup::Queued(_)));
        session.checked(turn("second", TurnState::InProgress), later);
        assert!(session.rank().is_none());
        session.checked(turn("second", TurnState::Completed), later);
        assert_eq!(session.rank(), Some((Priority::Review, later)));

        session.observe(RuntimeStatus::Running, later);
        session.observe(RuntimeStatus::Idle, later);
        session.checked(turn("interrupted", TurnState::Other), later);
        assert!(session.rank().is_none());
    }

    #[tokio::test]
    async fn leaving_idle_cancels_inflight_history_and_failed_checks_stop_retrying() {
        let now = Instant::now();
        let mut session = SessionAttention::new(now);
        session.observe(RuntimeStatus::Idle, now);
        let pending = tokio::spawn(std::future::pending());
        let handle = pending.abort_handle();
        session.lookup = Lookup::Checking(pending);
        session.observe(RuntimeStatus::Running, now);
        assert!(matches!(session.lookup, Lookup::Settled));
        tokio::task::yield_now().await;
        assert!(handle.is_finished());

        session.observe(RuntimeStatus::Idle, now);
        session.checked(None, now);
        assert!(matches!(session.lookup, Lookup::Queued(_)));
        session.checked(None, now);
        assert!(matches!(session.lookup, Lookup::Settled));
        assert!(session.rank().is_none());
    }

    #[tokio::test]
    async fn legacy_matches_recheck_live_identity_and_preserve_explicit_keys() {
        use crate::{
            browser::{SourceSpec, Update},
            config::SourceConfig,
            domain::{LaunchCommand, ProviderId, SessionSummary, SourceId},
        };

        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path();
        let source_id = SourceId("codex-test".into());
        let key = |id: &str| SessionKey {
            provider: ProviderId("codex".into()),
            source_id: source_id.clone(),
            native_id: id.into(),
        };
        let first = key("first");
        let second = key("second");
        let mut browser = Browser::new(vec![SourceSpec::Codex {
            binary: "/bin/false".into(),
            source: SourceConfig {
                id: source_id.clone(),
                home: folder.into(),
            },
        }]);
        let snapshot = |browser: &mut Browser, entries: &[(&SessionKey, bool)], error| {
            browser.apply(Update::Live {
                poll_started: std::time::Instant::now(),
                unsaved: Default::default(),
                generation: browser.generation,
                source: 0,
                statuses: entries
                    .iter()
                    .map(|(key, _)| ((*key).clone(), RuntimeStatus::Idle))
                    .collect(),
                folders: entries
                    .iter()
                    .map(|(key, _)| ((*key).clone(), folder.into()))
                    .collect(),
                sessions: entries
                    .iter()
                    .map(|(key, archived)| {
                        (
                            (*key).clone(),
                            SessionSummary {
                                key: (*key).clone(),
                                title: key.native_id.clone(),
                                cwd: None,
                                created_at: 0,
                                updated_at: 0,
                                archived: *archived,
                                can_accept_direct_input: None,
                                source_kind: None,
                                git: None,
                            },
                        )
                    })
                    .collect(),
                titles: BTreeMap::new(),
                error,
            });
        };
        let cmd = LaunchCommand {
            executable: "/bin/sleep".into(),
            args: vec!["60".into()],
            cwd: folder.into(),
            env: vec![],
        };
        let mut terminals = Manager::default();
        terminals
            .launch(&cmd, None, format!("New session · {}", folder.display()))
            .unwrap();
        let legacy_key = |manager: &Manager, browser: &Browser| {
            manager
                .context_key(manager.open_terminals().next().unwrap(), browser)
                .cloned()
        };

        snapshot(&mut browser, &[(&first, false)], None);
        assert_eq!(legacy_key(&terminals, &browser), Some(first.clone()));
        let mut attention = Attention::default();
        let mut session = SessionAttention::new(Instant::now());
        let task = tokio::spawn(std::future::pending());
        let handle = task.abort_handle();
        session.lookup = Lookup::Checking(task);
        attention.sessions.insert(first.clone(), session);

        snapshot(&mut browser, &[(&first, false), (&second, false)], None);
        assert!(legacy_key(&terminals, &browser).is_none());
        attention.update(&browser, &terminals).await;
        assert!(!attention.sessions.contains_key(&first));
        tokio::task::yield_now().await;
        assert!(handle.is_finished());

        snapshot(&mut browser, &[(&first, true)], None);
        assert!(legacy_key(&terminals, &browser).is_none());
        snapshot(&mut browser, &[(&second, false)], None);
        assert_eq!(legacy_key(&terminals, &browser), Some(second.clone()));
        snapshot(&mut browser, &[], Some("Connection lost".into()));
        assert!(legacy_key(&terminals, &browser).is_none());

        snapshot(&mut browser, &[(&second, false)], None);
        terminals
            .launch(&cmd, Some(first.clone()), "Known session".into())
            .unwrap();
        assert!(legacy_key(&terminals, &browser).is_none());
        assert_eq!(
            terminals.context_key(terminals.open_terminals().nth(1).unwrap(), &browser),
            Some(&first)
        );
        terminals.shutdown().await;
    }

    #[test]
    fn a_checkout_needs_linked_worktree_metadata_and_a_marker() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("nested");
        std::fs::create_dir(&folder).unwrap();
        let marker = root.path().join(".git");
        std::fs::write(&marker, "").unwrap();
        let mut browser = Browser::new(vec![]);
        assert!(!available_worktree(&browser, &folder));
        for (git_dir, available) in [
            (marker.clone(), false),
            (marker.join("worktrees/test"), true),
        ] {
            browser.apply_ownership(
                browser.git_generation,
                folder.clone(),
                Outcome::Repository {
                    repository: crate::git::Directory {
                        common_dir: marker.clone(),
                        git_dir,
                    },
                    root: Some(root.path().into()),
                },
            );
            assert_eq!(available_worktree(&browser, &folder), available);
        }
        browser.invalidate_git();
        assert!(available_worktree(&browser, &folder));
        std::fs::remove_file(marker).unwrap();
        assert!(!available_worktree(&browser, &folder));
    }
}
