use crate::{
    browser::safe_text,
    domain::SessionKey,
    error_dialog::{ErrorDialog, Event},
    inline_terminal::{DiscardTerminal, ExitNotice, Manager},
    modal::{self, Button, CachedBody},
    providers::{codex_release, codex_release::ReleaseOutcome, codex_terminals::Blocker},
    tui::Action,
    worktree_discard::SessionTarget,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{Frame, widgets::Paragraph};
use std::{
    cell::{Cell, RefCell},
    fmt::Write,
    path::PathBuf,
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

const REVIEW_BUTTONS: [Button<Action>; 2] = [
    Button {
        action: Action::CloseIdleRelease,
        label: "Cancel",
        enabled: true,
        primary: false,
    },
    Button {
        action: Action::ApplyIdleRelease,
        label: "Release",
        enabled: true,
        primary: true,
    },
];

const CLOSE_BUTTONS: [Button<Action>; 2] = [
    Button {
        action: Action::BackToIdleReleaseResults,
        ..REVIEW_BUTTONS[0]
    },
    Button {
        action: Action::ConfirmIdleReleaseClose,
        label: "Close terminals and retry",
        ..REVIEW_BUTTONS[1]
    },
];

struct Report {
    dialog: ErrorDialog,
    attempts: Vec<Attempt>,
    candidates: Vec<CloseCandidate>,
}

enum Page {
    Review(CachedBody),
    Report(Box<Report>),
}

#[derive(Clone)]
struct Attempt {
    target: SessionTarget,
    result: Result<ReleaseOutcome, String>,
    follow_up: Option<String>,
}

#[derive(Clone)]
struct CloseCandidate {
    key: SessionKey,
    terminals: Vec<DiscardTerminal>,
}

struct CloseRequest {
    candidate: CloseCandidate,
    reply: oneshot::Sender<Result<(), String>>,
}

struct Closing {
    key: SessionKey,
    remaining: Vec<u64>,
    reply: oneshot::Sender<Result<(), String>>,
}

pub struct Modal {
    state: PathBuf,
    targets: Vec<SessionTarget>,
    folder: bool,
    page: Page,
    close_review: Option<CachedBody>,
    focus: usize,
    scroll: u16,
    scroll_limit: Cell<u16>,
    status: String,
    progress: mpsc::UnboundedReceiver<String>,
    close_requests: mpsc::UnboundedReceiver<CloseRequest>,
    closing: Option<Closing>,
    task: Option<JoinHandle<Result<Vec<Attempt>, String>>>,
}

impl Modal {
    pub(crate) fn new(state: PathBuf, targets: Vec<SessionTarget>, folder: bool) -> Self {
        let mut body =
            String::from("Release these idle Codex sessions? You can reopen them later.\n");
        for target in &targets {
            let _ = write!(body, "\n{}\n", describe(target));
        }
        Self {
            state,
            targets,
            folder,
            page: Page::Review(CachedBody::new(body)),
            close_review: None,
            focus: 0,
            scroll: 0,
            scroll_limit: Cell::new(0),
            status: String::new(),
            progress: mpsc::unbounded_channel().1,
            close_requests: mpsc::unbounded_channel().1,
            closing: None,
            task: None,
        }
    }

    pub(crate) fn key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::Continue;
        }
        let confirm = self.close_review.is_some();
        if !confirm && let Page::Report(report) = &mut self.page {
            return match report.dialog.key(key) {
                Event::Copy => {
                    report.dialog.start_copy();
                    Action::Continue
                }
                Event::Close => Action::CloseIdleRelease,
                Event::FollowUp => Action::ReviewIdleReleaseClose,
                Event::None => Action::Continue,
            };
        }
        let limit = self.scroll_limit.get();
        self.scroll = self.scroll.min(limit);
        match key.code {
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down => self.scroll = self.scroll.saturating_add(1).min(limit),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(10).min(limit),
            KeyCode::Home => self.scroll = 0,
            KeyCode::End => self.scroll = limit,
            _ if self.executing() => {}
            KeyCode::Esc if confirm => return Action::BackToIdleReleaseResults,
            KeyCode::Esc => return Action::CloseIdleRelease,
            KeyCode::Tab | KeyCode::BackTab => {
                modal::cycle(&mut self.focus, &[true, true], key.code == KeyCode::BackTab);
            }
            _ => {
                let buttons = if confirm {
                    &CLOSE_BUTTONS
                } else {
                    &REVIEW_BUTTONS
                };
                return modal::activate(key, buttons, self.focus).unwrap_or(Action::Continue);
            }
        }
        Action::Continue
    }

    pub(crate) fn draw(&self, frame: &mut Frame<'_>) {
        let (title, body, buttons) = match (&self.page, &self.close_review) {
            (_, Some(body)) => ("Close terminals and retry", body, &CLOSE_BUTTONS),
            (Page::Report(report), None) => return report.dialog.draw(frame),
            (Page::Review(body), None) => (
                if self.folder {
                    "Release idle sessions"
                } else {
                    "Release idle session"
                },
                body,
                &REVIEW_BUTTONS,
            ),
        };
        let inner = modal::shell(frame, title, 78, 24);
        let regions = modal::regions(inner);
        self.scroll_limit
            .set(body.draw(frame, regions.body, self.scroll));
        modal::static_body(frame, regions.status, &self.status);
        if !self.executing() {
            modal::buttons(frame, regions.actions, buttons, Some(self.focus));
            frame.render_widget(
                Paragraph::new("Tab selects · Enter activates · Esc cancels"),
                regions.hints,
            );
        }
    }

    pub(crate) fn wait_for_operation(&mut self) {
        self.status = "Wait for the current operation to finish, then try again.".into();
    }

    pub(crate) fn start(&mut self) {
        let state = self.state.clone();
        let targets = self.targets.clone();
        let (progress, receiver) = mpsc::unbounded_channel();
        self.progress = receiver;
        self.status = format!("Releasing idle sessions… 1/{}", targets.len());
        self.task = Some(tokio::spawn(async move {
            let _lock = crate::folder_move::lock(&state)?;
            let mut attempts = Vec::new();
            let total = targets.len();
            for (index, target) in targets.into_iter().enumerate() {
                let _ = progress.send(format!("Releasing idle sessions… {}/{total}", index + 1));
                let result = release(&target).await;
                attempts.push(Attempt {
                    target,
                    result,
                    follow_up: None,
                });
            }
            Ok(attempts)
        }));
    }

    pub(crate) fn review_close(&mut self) {
        let Page::Report(report) = &mut self.page else {
            return;
        };
        if report.candidates.is_empty() {
            return;
        }
        let mut body = String::from(
            "Close the listed Tracr terminals and retry release? Saved conversations remain available.\n",
        );
        for candidate in &report.candidates {
            let attempt = report
                .attempts
                .iter()
                .find(|attempt| attempt.target.session.key == candidate.key);
            if let Some(attempt) = attempt {
                let _ = write!(body, "\n{}\n", describe(&attempt.target));
            }
            for terminal in &candidate.terminals {
                let _ = writeln!(
                    body,
                    "  Terminal {} · {}",
                    terminal.id,
                    safe_text(&terminal.title)
                );
            }
        }
        self.close_review = Some(CachedBody::new(body));
        self.focus = 0;
        self.scroll = 0;
        self.status.clear();
    }

    pub(crate) fn back_to_results(&mut self) {
        self.close_review = None;
        if let Page::Report(report) = &mut self.page {
            report.dialog.button_focus = 1;
        }
    }

    pub(crate) fn start_close(&mut self) {
        let Page::Report(report) = &self.page else {
            return;
        };
        if self.close_review.is_none() {
            return;
        }
        let candidates = report.candidates.clone();
        let mut attempts = report.attempts.clone();
        let state = self.state.clone();
        let (progress, receiver) = mpsc::unbounded_channel();
        self.progress = receiver;
        let (requests, receiver) = mpsc::unbounded_channel();
        self.close_requests = receiver;
        self.status = "Checking the listed terminals…".into();
        self.task = Some(tokio::spawn(async move {
            let _lock = crate::folder_move::lock(&state)?;
            for candidate in candidates {
                let key = candidate.key.clone();
                let Some(parent) = attempts
                    .iter_mut()
                    .find(|attempt| attempt.target.session.key == key)
                else {
                    continue;
                };
                let _ = progress
                    .send("Checking for active conversations and background commands…".into());
                if let Err(error) =
                    close_parent(&parent.target, candidate, &requests, &progress).await
                {
                    parent.follow_up = Some(error);
                    continue;
                }
                let _ = progress.send("Retrying release after terminal exit…".into());
                parent.result = release(&parent.target).await;
                parent.follow_up = Some(format!(
                    "Tracr terminal closed. {}",
                    result_text(&parent.result)
                ));
                for attempt in &mut attempts {
                    if attempt.target.session.key.source_id == key.source_id
                        && let Ok(ReleaseOutcome::SideChat(parent_id)) = &attempt.result
                        && *parent_id == key.native_id
                    {
                        attempt.follow_up = Some(check_side_chat(&attempt.target, parent_id).await);
                    }
                }
            }
            Ok(attempts)
        }));
    }

    pub(crate) fn tracks_terminal(&self, id: u64) -> bool {
        self.closing
            .as_ref()
            .is_some_and(|closing| closing.remaining.contains(&id))
    }

    pub(crate) fn poll_terminals(&mut self, manager: &mut Manager, exits: &[ExitNotice]) {
        if let Some(closing) = self.closing.as_mut() {
            let unverified = exits
                .iter()
                .any(|exit| closing.remaining.contains(&exit.id) && !exit.exit_verified);
            closing.remaining.retain(|id| {
                !exits
                    .iter()
                    .any(|exit| exit.id == *id && exit.exit_verified)
            });
            if closing.reply.is_closed() || unverified || closing.remaining.is_empty() {
                let closing = self.closing.take().expect("closing terminals");
                let result = if unverified {
                    Err("Tracr could not verify terminal exit. Release was skipped.".into())
                } else if !manager.session_terminals(&closing.key).is_empty() {
                    Err("A terminal opened during closure. Review the session again.".into())
                } else {
                    Ok(())
                };
                let _ = closing.reply.send(result);
            }
        }
        if self.closing.is_none()
            && let Ok(request) = self.close_requests.try_recv()
            && !request.reply.is_closed()
        {
            self.close(request, manager);
        }
    }

    fn close(&mut self, request: CloseRequest, manager: &mut Manager) {
        let CloseRequest {
            candidate: CloseCandidate { key, terminals },
            reply,
        } = request;
        let current = manager.session_terminals(&key);
        if current.len() != terminals.len()
            || !current.iter().all(|terminal| terminals.contains(terminal))
        {
            let _ = reply.send(Err(
                "The terminal list changed. Review the session again.".into()
            ));
            return;
        }
        match manager.close_session_terminals(&key, &terminals) {
            Ok(closing)
                if closing.len() == terminals.len()
                    && closing.iter().all(|terminal| terminals.contains(terminal)) =>
            {
                self.closing = Some(Closing {
                    key,
                    remaining: closing.into_iter().map(|terminal| terminal.id).collect(),
                    reply,
                });
            }
            _ => {
                let _ = reply.send(Err("The terminal list changed or Tracr could not request closure. Review the session again.".into()));
            }
        }
    }

    pub(crate) fn executing(&self) -> bool {
        self.task.is_some()
    }

    pub(crate) fn ready(&self) -> bool {
        !self.progress.is_empty()
            || self.task.as_ref().is_some_and(JoinHandle::is_finished)
            || matches!(&self.page, Page::Report(report) if report.dialog.copy_task.as_ref().is_some_and(JoinHandle::is_finished))
    }

    pub(crate) async fn tick(&mut self, manager: &RefCell<Manager>) -> bool {
        if let Page::Report(report) = &mut self.page {
            report.dialog.tick().await;
        }
        while let Ok(status) = self.progress.try_recv() {
            self.status = status;
        }
        if !self.task.as_ref().is_some_and(JoinHandle::is_finished) {
            return false;
        }
        let task = self.task.take().expect("finished release task");
        let result = task.await;
        let mut candidates = Vec::new();
        let mut attempts = Vec::new();
        let dialog = match result {
            Ok(Ok(completed)) => {
                attempts = completed;
                if self.folder && matches!(self.page, Page::Review(_)) {
                    candidates = close_candidates(&attempts, &manager.borrow());
                }
                results_dialog(&attempts, &candidates)
            }
            Ok(Err(error)) => {
                ErrorDialog::new("Idle release failed", "Could not start release.", error)
            }
            Err(error) => ErrorDialog::new(
                "Idle release failed",
                "The release task stopped early.",
                error.to_string(),
            ),
        };
        self.close_review = None;
        self.page = Page::Report(Box::new(Report {
            dialog,
            attempts,
            candidates,
        }));
        true
    }
}

fn close_candidates(attempts: &[Attempt], manager: &Manager) -> Vec<CloseCandidate> {
    attempts
        .iter()
        .filter_map(|attempt| {
            if !matches!(attempt.result, Ok(ReleaseOutcome::StillLoaded)) {
                return None;
            }
            let key = &attempt.target.session.key;
            let terminals = manager.session_terminals(key);
            (!terminals.is_empty() && terminals.iter().all(|terminal| terminal.owned)).then(|| {
                CloseCandidate {
                    key: key.clone(),
                    terminals,
                }
            })
        })
        .collect()
}

fn results_dialog(attempts: &[Attempt], candidates: &[CloseCandidate]) -> ErrorDialog {
    let mut body = String::new();
    for attempt in attempts {
        let message = if let Some(message) = &attempt.follow_up {
            message.clone()
        } else {
            match &attempt.result {
                Ok(ReleaseOutcome::StillLoaded)
                    if candidates
                        .iter()
                        .any(|candidate| candidate.key == attempt.target.session.key) =>
                {
                    "Still loaded in Codex. Tracr can review the terminals for this session.".into()
                }
                Ok(ReleaseOutcome::SideChat(parent)) => {
                    let mut parent_key = attempt.target.session.key.clone();
                    parent_key.native_id.clone_from(parent);
                    if let Some(parent) = attempts
                        .iter()
                        .find(|other| other.target.session.key == parent_key)
                    {
                        format!(
                            "This session is a side chat. Parent: {}. Close it in the parent session.",
                            parent.target.session.title
                        )
                    } else {
                        result_text(&attempt.result)
                    }
                }
                _ => result_text(&attempt.result),
            }
        };
        let _ = writeln!(
            body,
            "{}\n{}\n",
            describe(&attempt.target),
            safe_text(&message)
        );
    }
    let mut dialog = ErrorDialog::information("Idle release results", body);
    if !candidates.is_empty() {
        dialog.set_follow_up("Close listed terminals and retry…");
    }
    dialog
}

async fn close_parent(
    parent: &SessionTarget,
    candidate: CloseCandidate,
    requests: &mpsc::UnboundedSender<CloseRequest>,
    progress: &mpsc::UnboundedSender<String>,
) -> Result<(), String> {
    codex_release::verify_terminal_close(
        &parent.source.binary,
        &parent.source.config(),
        &parent.session,
    )
    .await
    .map_err(|error| format!("Terminal left open. {error}"))?;
    let (reply, result) = oneshot::channel();
    let _ = progress.send("Waiting for verified terminal exit…".into());
    requests
        .send(CloseRequest { candidate, reply })
        .map_err(|_| "Tracr could not request terminal closure.".to_owned())?;
    tokio::time::timeout(Duration::from_secs(8), result)
        .await
        .map_err(|_| "Tracr did not verify terminal exit in time. Release was skipped.".to_owned())?
        .map_err(|_| "Tracr lost the terminal close result. Release was skipped.".to_owned())?
}

async fn check_side_chat(target: &SessionTarget, parent: &str) -> String {
    match codex_release::side_chat_loaded(
        &target.source.binary,
        &target.source.config(),
        &target.session,
        parent,
    )
    .await
    {
        Ok(false) => "Side chat unloaded after closing the parent terminal.".into(),
        Ok(true) => "Side chat is still loaded. Close it in its parent Codex session.".into(),
        Err(error) => format!("Could not verify side chat status. {error}"),
    }
}

fn describe(target: &SessionTarget) -> String {
    let directory = target
        .session
        .cwd
        .as_deref()
        .expect("reviewed session directory");
    format!(
        "{}\n  {} · Codex home {}",
        safe_text(&target.session.title),
        safe_text(&directory.display().to_string()),
        safe_text(&target.source.home.display().to_string()),
    )
}

async fn release(target: &SessionTarget) -> Result<ReleaseOutcome, String> {
    codex_release::release_reviewed_idle(
        &target.source.binary,
        &target.source.config(),
        &target.session,
    )
    .await
}

fn result_text(result: &Result<ReleaseOutcome, String>) -> String {
    match result {
        Ok(ReleaseOutcome::Released) => "Released.".into(),
        Ok(ReleaseOutcome::AlreadyUnloaded) => "Already unloaded.".into(),
        Ok(ReleaseOutcome::StillLoaded) => {
            "Still loaded in Codex. Close the session in its Codex client and retry.".into()
        }
        Ok(ReleaseOutcome::SideChat(_)) => {
            "This session is a side chat. Close it in its parent Codex session.".into()
        }
        Ok(ReleaseOutcome::Spawned) => {
            "This session was spawned by another conversation. Close its parent Codex session."
                .into()
        }
        Ok(ReleaseOutcome::Busy) => "Active or live status could not be verified.".into(),
        Ok(ReleaseOutcome::Terminals(Blocker::Commands(_))) => {
            "Background commands are running. Close them in Codex before retrying.".into()
        }
        Ok(ReleaseOutcome::Terminals(Blocker::Unavailable(error))) => {
            format!("Could not verify background commands. {error}")
        }
        Ok(ReleaseOutcome::Unavailable) => "Could not connect to the shared Codex server.".into(),
        Err(error) => format!("Release failed. {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{LaunchCommand, ProviderId, SourceId};

    fn key(id: &str) -> SessionKey {
        SessionKey {
            provider: ProviderId("codex".into()),
            source_id: SourceId("fixture".into()),
            native_id: id.into(),
        }
    }

    #[test]
    fn terminal_close_rejects_replacements_and_targets_only_the_reviewed_session() {
        let mut manager = Manager::default();
        let folder = tempfile::tempdir().unwrap();
        let selected = key("selected");
        for key in [selected.clone(), key("unrelated")] {
            manager
                .launch(
                    &LaunchCommand {
                        executable: "/bin/sh".into(),
                        args: vec!["-c".into(), "exec sleep 30".into()],
                        cwd: folder.path().into(),
                        env: vec![],
                    },
                    Some(key.clone()),
                    key.native_id,
                )
                .unwrap();
        }
        let mut reviewed = manager.session_terminals(&selected);
        reviewed[0].id += 1000;
        let mut modal = Modal::new(folder.path().into(), vec![], true);
        let (reply, mut result) = oneshot::channel();
        modal.close(
            CloseRequest {
                candidate: CloseCandidate {
                    key: selected.clone(),
                    terminals: reviewed,
                },
                reply,
            },
            &mut manager,
        );
        assert!(
            result
                .try_recv()
                .unwrap()
                .unwrap_err()
                .contains("terminal list changed")
        );
        assert!(modal.closing.is_none());
        assert_eq!(manager.open_terminals().count(), 2);
        assert!(
            manager
                .open_terminals()
                .all(|terminal| !terminal.is_closing())
        );
        let candidate = CloseCandidate {
            terminals: manager.session_terminals(&selected),
            key: selected.clone(),
        };
        let (reply, _result) = oneshot::channel();
        modal.close(CloseRequest { candidate, reply }, &mut manager);
        assert!(modal.closing.is_some());
        for terminal in manager.open_terminals() {
            assert_eq!(
                terminal.is_closing(),
                terminal.key.as_ref() == Some(&selected)
            );
        }
    }

    #[test]
    fn unverified_terminal_exit_blocks_release_retry() {
        let mut modal = Modal::new(PathBuf::new(), vec![], true);
        let (reply, mut result) = oneshot::channel();
        modal.closing = Some(Closing {
            key: key("selected"),
            remaining: vec![1],
            reply,
        });
        modal.poll_terminals(
            &mut Manager::default(),
            &[ExitNotice {
                preview_owner: None,
                id: 1,
                exit_verified: false,
                message: String::new(),
                failed: true,
                was_active: true,
            }],
        );
        assert!(
            result
                .try_recv()
                .unwrap()
                .unwrap_err()
                .contains("could not verify terminal exit")
        );
        assert!(modal.closing.is_none());
    }
}
