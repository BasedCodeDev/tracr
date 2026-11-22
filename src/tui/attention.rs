use super::{View, open_session_terminal};
use crate::{
    browser::Browser,
    domain::{RuntimeStatus, SessionKey},
    git_discovery::Outcome,
    inline_terminal::{Manager, Session},
};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

const NO_DESTINATION: &str = "No other sessions need attention";

#[derive(Default)]
pub struct Attention {
    since: BTreeMap<SessionKey, Instant>,
    pub(super) notice_until: Option<Instant>,
}

impl Attention {
    fn observe<'a>(&mut self, now: Instant, keys: impl Iterator<Item = &'a SessionKey>) {
        self.since = keys
            .map(|key| (key.clone(), self.since.get(key).copied().unwrap_or(now)))
            .collect();
    }

    pub(super) fn update(&mut self, browser: &Browser, terminals: &Manager) {
        self.observe(
            Instant::now(),
            waiting_terminals(browser, terminals).map(|(key, _)| key),
        );
    }

    pub(super) fn notice(&self) -> Option<&'static str> {
        self.notice_until
            .filter(|deadline| Instant::now() < *deadline)
            .map(|_| NO_DESTINATION)
    }

    fn rank<'a>(&self, key: &'a SessionKey) -> (Instant, &'a SessionKey) {
        (self.since[key], key)
    }
}

fn waiting_terminals<'a>(
    browser: &'a Browser,
    terminals: &'a Manager,
) -> impl Iterator<Item = (&'a SessionKey, &'a Session)> {
    terminals.open_terminals().filter_map(|terminal| {
        let key = terminals.conversation_key(terminal)?;
        (!terminal.is_closing()
            && key.provider.0 == "codex"
            && matches!(
                terminals.conversation_status(terminal, browser),
                RuntimeStatus::Waiting { .. }
            ))
        .then_some((key, terminal))
    })
}

fn available_worktree(browser: &Browser, folder: &Path) -> bool {
    matches!(
        browser.ownership.get(folder).and_then(|record| record.effective()),
        Some(Outcome::Repository { repository, root: Some(root) })
            if repository.git_dir != repository.common_dir
                && folder.is_dir()
                && root.join(".git").is_file()
    )
}

pub(super) fn next(browser: &mut Browser, view: &mut View) {
    let ids = {
        let terminals = view.terminals.borrow();
        view.attention.update(browser, &terminals);
        let current = terminals
            .open_terminals()
            .find(|terminal| Some(terminal.id) == terminals.active)
            .and_then(|terminal| terminals.conversation_key(terminal));
        let mut targets: Vec<_> = waiting_terminals(browser, &terminals)
            .filter(|(key, terminal)| {
                Some(terminal.id) != terminals.active
                    && Some(*key) != current
                    && browser
                        .session_record(key)
                        .is_some_and(|session| !session.archived)
                    && available_worktree(browser, &terminal.folder)
            })
            .map(|(key, terminal)| (view.attention.rank(key), terminal.id))
            .collect();
        targets.sort_unstable();
        targets.into_iter().map(|(_, id)| id).collect::<Vec<_>>()
    };

    for id in ids {
        open_session_terminal(browser, view, id);
        let mut terminals = view.terminals.borrow_mut();
        if terminals.active == Some(id) {
            view.attention.notice_until = None;
            return;
        }
        // Attachment errors belong to the attempted target. Try the next one.
        terminals.input_error.take();
    }
    view.attention.notice_until = Some(Instant::now() + Duration::from_secs(2));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oldest_wait_wins_then_session_key_and_reentry_resets_the_wait() {
        let key = |id: &str| SessionKey {
            provider: crate::domain::ProviderId("codex".into()),
            source_id: crate::domain::SourceId("fixture".into()),
            native_id: id.into(),
        };
        let a = key("a");
        let b = key("b");
        let c = key("c");
        let now = Instant::now();
        let mut attention = Attention::default();
        attention.observe(now, [&c, &b].into_iter());
        attention.observe(now + Duration::from_secs(1), [&a, &c, &b].into_iter());
        let ordered = |attention: &Attention| {
            let mut keys = [&a, &b, &c];
            keys.sort_by_key(|key| attention.rank(key));
            keys
        };
        assert_eq!(ordered(&attention), [&b, &c, &a]);

        attention.observe(now + Duration::from_secs(2), [&a, &c].into_iter());
        assert!(!attention.since.contains_key(&b));
        attention.observe(now + Duration::from_secs(3), [&b, &a, &c].into_iter());
        assert_eq!(ordered(&attention), [&c, &a, &b]);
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
