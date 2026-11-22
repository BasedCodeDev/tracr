use super::{View, open_session_terminal};
use crate::{
    browser::Browser,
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

#[derive(Default)]
pub struct Attention {
    sessions: BTreeMap<SessionKey, SessionAttention>,
    notice: Option<(Instant, &'static str)>,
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
    pub(super) async fn update(&mut self, browser: &Browser, terminals: &Manager) {
        let now = Instant::now();
        let observed: BTreeMap<_, _> = codex_terminals(terminals)
            .map(|(key, terminal)| {
                let status = terminals.conversation_status(terminal, browser);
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

fn codex_terminals(terminals: &Manager) -> impl Iterator<Item = (&SessionKey, &Session)> {
    terminals.open_terminals().filter_map(|terminal| {
        let key = terminals.conversation_key(terminal)?;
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
    codex_terminals(terminals).filter(|(key, terminal)| eligible(browser, key, terminal))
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

pub(super) fn next(browser: &mut Browser, view: &mut View) {
    let (targets, checking) = {
        let terminals = view.terminals.borrow();
        let current = terminals
            .open_terminals()
            .find(|terminal| Some(terminal.id) == terminals.active)
            .and_then(|terminal| terminals.conversation_key(terminal));
        let mut targets = Vec::new();
        let mut checking = false;
        for (key, terminal) in eligible_terminals(browser, &terminals) {
            if Some(terminal.id) == terminals.active
                || Some(key) == current
                || !available_worktree(browser, &terminal.folder)
            {
                continue;
            }
            let status = terminals.conversation_status(terminal, browser);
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
    for (priority, _, _, id) in targets {
        open_session_terminal(browser, view, id);
        if view.terminals.borrow().active == Some(id) {
            view.attention.notice = None;
            if priority == Priority::Review
                && let Some(owner) = view.checkout_preview_owner()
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
