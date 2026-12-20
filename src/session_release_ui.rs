use crate::{
    browser::safe_text,
    domain::{SessionKey, SessionSummary},
    error_dialog::{ErrorDialog, Event},
    inline_terminal::{DiscardTerminal, ExitNotice, Manager},
    modal::{self, Button, CachedBody},
    providers::{
        codex_release,
        codex_release::{ActiveTurn, LiveWork, ReleaseOutcome},
        codex_terminals::{Blocker, Terminal},
    },
    terminal_host::StopConfirmation,
    tui::Action,
    worktree_discard::SessionTarget,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{Frame, widgets::Paragraph};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, hash_map::Entry},
    fmt::Write,
    path::PathBuf,
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

mod family;
pub(crate) use family::{SingleOutcome, StopPlan};

const REVIEW_BUTTONS: [Button<Action>; 2] = [
    Button {
        action: Action::CloseSessionRelease,
        label: "Cancel",
        enabled: true,
        primary: false,
    },
    Button {
        action: Action::ApplySessionRelease,
        label: "Stop",
        enabled: true,
        primary: true,
    },
];

const CLOSE_BUTTONS: [Button<Action>; 2] = [
    Button {
        action: Action::BackToReleaseResults,
        ..REVIEW_BUTTONS[0]
    },
    Button {
        action: Action::ConfirmReleaseFollowUp,
        label: "Stop sessions and recheck",
        ..REVIEW_BUTTONS[1]
    },
];

struct Report {
    dialog: ErrorDialog,
    attempts: Vec<Attempt>,
    next: Option<Next>,
}

#[derive(Clone)]
enum Next {
    Interrupt(Vec<(SessionKey, ActiveTurn)>),
    Cleanup {
        commands: Vec<(SessionKey, Vec<Terminal>)>,
        terminals: Vec<CloseCandidate>,
    },
    Expand(Vec<SessionTarget>),
}

impl Next {
    fn label(&self) -> &'static str {
        match self {
            Self::Interrupt(_) => "Interrupt listed turns and retry…",
            Self::Cleanup {
                commands,
                terminals,
            } if commands.is_empty() && !terminals.is_empty() => "Stop listed sessions…",
            Self::Cleanup { terminals, .. } if terminals.is_empty() => {
                "Stop listed commands and retry…"
            }
            Self::Cleanup { .. } => "Stop commands and sessions…",
            Self::Expand(_) => "Review parent and affected chats…",
        }
    }

    fn confirmation(&self) -> &'static str {
        match self {
            Self::Interrupt(_) => {
                "Interrupt the listed Codex turns? This stops the running or waiting work."
            }
            Self::Cleanup {
                commands,
                terminals,
            } if commands.is_empty() && !terminals.is_empty() => {
                "Stop the listed sessions? You can reopen their saved conversations."
            }
            Self::Cleanup { .. } => {
                "Stop the listed commands and sessions? You can reopen their saved conversations."
            }
            Self::Expand(_) => {
                "Include the parent session and these affected chats? Tracr will review their work before stopping it."
            }
        }
    }

    fn button(&self) -> &'static str {
        match self {
            Self::Interrupt(_) => "Interrupt listed turns",
            Self::Cleanup {
                commands,
                terminals,
            } if commands.is_empty() && !terminals.is_empty() => "Stop sessions and recheck",
            Self::Cleanup { terminals, .. } if terminals.is_empty() => "Stop commands and retry",
            Self::Cleanup { .. } => "Stop commands and sessions",
            Self::Expand(_) => "Include listed chats",
        }
    }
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
    turn: Option<ActiveTurn>,
    family: Vec<SessionTarget>,
    blocked: bool,
}

#[derive(Clone)]
struct CloseCandidate {
    key: SessionKey,
    terminals: Vec<DiscardTerminal>,
}

struct CloseSnapshot {
    home: PathBuf,
    scoped: family::TerminalSnapshot,
    keys: Vec<SessionKey>,
    single_chat: bool,
    groups: Vec<crate::terminal_host::ReviewedProcess>,
}

struct CloseRequest {
    expires: tokio::time::Instant,
    snapshot: Option<CloseSnapshot>,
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
    group: Option<StopPlan>,
    page: Page,
    close_review: Option<(CachedBody, &'static str)>,
    focus: usize,
    scroll: u16,
    scroll_limit: Cell<u16>,
    status: String,
    progress: mpsc::UnboundedReceiver<String>,
    closer: TerminalCloser,
    task: Option<JoinHandle<Result<Vec<Attempt>, String>>>,
}

impl Modal {
    pub(crate) fn new(state: PathBuf, targets: Vec<SessionTarget>, folder: bool) -> Self {
        let mut body =
            String::from("Stop the selected Codex sessions? You can reopen them later.\n");
        for target in &targets {
            let _ = write!(body, "\n{}\n", describe(target));
        }
        Self {
            state,
            targets,
            folder,
            group: None,
            page: Page::Review(CachedBody::new(body)),
            close_review: None,
            focus: 0,
            scroll: 0,
            scroll_limit: Cell::new(0),
            status: String::new(),
            progress: mpsc::unbounded_channel().1,
            closer: TerminalCloser::new(),
            task: None,
        }
    }

    pub(crate) fn group_review(state: PathBuf, target: SessionTarget, plan: StopPlan) -> Self {
        let mut modal = Self::new(state, vec![target], false);
        modal.page = Page::Review(CachedBody::new(plan.description()));
        modal.group = Some(plan);
        modal
    }

    pub(crate) fn group_choice(&self) -> Option<(PathBuf, SessionTarget, StopPlan)> {
        Some((
            self.state.clone(),
            self.targets.first()?.clone(),
            self.group.clone()?,
        ))
    }

    pub(crate) fn state_dir(&self) -> &std::path::Path {
        &self.state
    }

    pub(crate) fn pending_target(&self) -> Option<&SessionTarget> {
        (!self.folder
            && self.group.is_none()
            && self.targets.len() == 1
            && matches!(self.page, Page::Review(_))
            && self.task.is_none())
        .then(|| &self.targets[0])
    }

    pub(crate) fn stop_confirmation(&self, key: &SessionKey) -> Option<StopConfirmation> {
        let target = self
            .pending_target()
            .filter(|target| &target.session.key == key)?;
        let mut session = target.session.clone();
        let cwd = session.cwd.take().as_deref().map(Into::into);
        Some(StopConfirmation {
            state: self.state.as_path().into(),
            binary: target.source.binary.as_path().into(),
            home: target.source.home.as_path().into(),
            source_id: target.source.id.clone(),
            session,
            cwd,
            focus: self.focus,
            scroll: self.scroll,
        })
    }

    pub(crate) fn from_confirmation(stop: StopConfirmation) -> Self {
        let mut session = stop.session;
        session.cwd = stop.cwd.map(|path| path.path());
        let source = crate::folder_move::Source {
            id: stop.source_id,
            binary: stop.binary.path(),
            home: stop.home.path(),
        };
        let mut modal = Self::new(
            stop.state.path(),
            vec![SessionTarget { source, session }],
            false,
        );
        modal.focus = stop.focus.min(REVIEW_BUTTONS.len() - 1);
        modal.scroll = stop.scroll;
        modal
    }

    pub(crate) fn mouse_scroll(&mut self, top: u16) {
        if self.close_review.is_none()
            && let Page::Report(r) = &mut self.page
        {
            r.dialog.scroll = top;
        } else {
            self.scroll = top;
        }
    }
    pub(crate) fn focus_button(&mut self, i: usize) {
        if self.close_review.is_none()
            && let Page::Report(r) = &mut self.page
        {
            r.dialog.button_focus = i;
        } else {
            self.focus = i;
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
                Event::Close => Action::CloseSessionRelease,
                Event::FollowUp => Action::ReviewReleaseFollowUp,
                Event::None | Event::DismissProjectPrompt => Action::Continue,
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
            KeyCode::Esc if confirm => return Action::BackToReleaseResults,
            KeyCode::Esc => return Action::CloseSessionRelease,
            KeyCode::Tab | KeyCode::BackTab => {
                modal::cycle(&mut self.focus, &[true, true], key.code == KeyCode::BackTab);
            }
            _ => {
                let buttons = self
                    .close_review
                    .as_ref()
                    .map_or(REVIEW_BUTTONS, |(_, label)| confirm_buttons(label));
                return modal::activate(key, &buttons, self.focus).unwrap_or(Action::Continue);
            }
        }
        Action::Continue
    }

    pub(crate) fn draw_with_hints(&self, frame: &mut Frame<'_>, hint: &dyn Fn(&str) -> String) {
        let (title, body, buttons) = match (&self.page, &self.close_review) {
            (_, Some((body, label))) => (*label, body, confirm_buttons(label)),
            (Page::Report(report), None) => {
                return report.dialog.draw_with_animation(frame, None, hint);
            }
            (Page::Review(body), None) => (
                if self.folder {
                    "Stop sessions"
                } else {
                    "Stop session"
                },
                body,
                REVIEW_BUTTONS,
            ),
        };
        let inner = modal::shell(frame, title, 78, 24);
        let regions = modal::regions(inner);
        self.scroll_limit
            .set(body.draw(frame, regions.body, self.scroll));
        modal::static_body(frame, regions.status, &self.status);
        if !self.executing() {
            if let Some(group) = &self.group {
                modal::buttons_with_labels(
                    frame,
                    regions.actions,
                    &buttons,
                    Some(self.focus),
                    &["Cancel", &group.label()],
                );
            } else {
                modal::buttons(frame, regions.actions, &buttons, Some(self.focus));
            }
            frame.render_widget(
                Paragraph::new(hint("Tab selects · Enter activates · Esc cancels")),
                regions.hints,
            );
        }
    }

    pub(crate) fn wait_for_operation(&mut self) {
        self.status = "Wait for the current operation to finish, then try again.".into();
    }

    pub(crate) fn start(&mut self, manager: &Manager) {
        let state = self.state.clone();
        let targets = self.targets.clone();
        let managed = managed_sessions(manager);
        let (progress, receiver) = mpsc::unbounded_channel();
        self.progress = receiver;
        self.status = format!("Checking session activity… 1/{}", targets.len());
        self.task = Some(spawn_folder_stop(async move {
            let _lock = crate::folder_move::lock(&state)?;
            let mut attempts = Vec::new();
            let mut inventories = HashMap::new();
            let mut targets = targets;
            let mut seen: HashSet<_> = targets.iter().map(|t| t.session.key.clone()).collect();
            let mut sources = HashSet::new();
            for root in targets.clone() {
                if !sources.insert(root.source.id.clone()) {
                    continue;
                }
                match codex_release::stop_inventory(
                    &root.source.binary,
                    &root.source.config(),
                    codex_release::StopSelection::Pinned(&root.session),
                )
                .await
                {
                    Ok(inventory) => loop {
                        let count = seen.len();
                        for (session, _) in &inventory {
                            if session
                                .parent_key()
                                .is_some_and(|parent| seen.contains(&parent))
                                && seen.insert(session.key.clone())
                            {
                                targets.push(SessionTarget {
                                    source: root.source.clone(),
                                    session: session.clone(),
                                });
                            }
                        }
                        if seen.len() == count {
                            break;
                        }
                    },
                    Err(error) => {
                        inventories.insert(root.source.id.clone(), Err(error));
                    }
                }
            }
            let total = targets.len();
            for (index, target) in targets.into_iter().enumerate() {
                let _ = progress.send(format!("Checking session activity… {}/{total}", index + 1));
                let inventory = match inventories.entry(target.source.id.clone()) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => entry.insert(
                        codex_release::release_inventory(
                            &target.source.binary,
                            &target.source.config(),
                        )
                        .await,
                    ),
                };
                let attempt = match inventory {
                    Ok(ids) if ids.contains(&target.session.key.native_id) => {
                        inspect(target, &managed, true).await
                    }
                    Ok(_) => {
                        let source = target.source.config();
                        let key = target.session.key.clone();
                        let tracked = managed.contains(&key);
                        let result = match crate::providers::codex_standalone::exact_writer(&source.home, &key.native_id) {
                            Ok(Some(_)) if !tracked => Ok(ReleaseOutcome::StillLoaded),
                            Ok(None) if !tracked => Ok(ReleaseOutcome::AlreadyUnloaded),
                            Err(error) => Err(format!("Unverified · {error}")),
                            _ => Err("Codex could not verify the work in this open session. Exit from the session to stop it.".into()),
                        };
                        Attempt::new(target, result)
                    }
                    Err(error) => Attempt::new(target, Err(error.clone())),
                };
                attempts.push(attempt);
            }
            Ok(attempts)
        }));
    }

    pub(crate) fn review_follow_up(&mut self) {
        let Page::Report(report) = &mut self.page else {
            return;
        };
        let Some(next) = &report.next else { return };
        let mut body = format!("{}\n", next.confirmation());
        match next {
            Next::Interrupt(turns) => {
                for (key, turn) in turns {
                    let _ = write!(
                        body,
                        "\n{}\n  {} · turn {}\n",
                        describe_key(&report.attempts, key),
                        turn.status.label().unwrap_or("Active"),
                        safe_text(&turn.id)
                    );
                }
            }
            Next::Cleanup {
                commands,
                terminals,
            } => {
                for (key, commands) in commands {
                    let _ = write!(body, "\n{}\n", describe_key(&report.attempts, key));
                    for command in commands {
                        let _ = writeln!(
                            body,
                            "  Stop {}\n    {}",
                            safe_text(&command.command),
                            safe_text(&command.cwd)
                        );
                    }
                }
                for candidate in terminals {
                    let _ = write!(
                        body,
                        "\n{}\n",
                        describe_key(&report.attempts, &candidate.key)
                    );
                    for terminal in &candidate.terminals {
                        let _ = writeln!(body, "  Stop {}", safe_text(&terminal.title));
                    }
                }
            }
            Next::Expand(targets) => {
                for target in targets {
                    let _ = write!(body, "\n{}\n", describe(target));
                }
            }
        }
        self.close_review = Some((CachedBody::new(body), next.button()));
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

    pub(crate) fn start_follow_up(&mut self, manager: &Manager) {
        let Page::Report(report) = &self.page else {
            return;
        };
        if self.close_review.is_none() {
            return;
        }
        let Some(next) = report.next.clone() else {
            return;
        };
        let mut attempts = report.attempts.clone();
        let mut managed = managed_sessions(manager);
        let state = self.state.clone();
        let (progress, receiver) = mpsc::unbounded_channel();
        self.progress = receiver;
        let (requests, receiver) = mpsc::unbounded_channel();
        self.closer.close_requests = receiver;
        self.status = "Checking the reviewed work…".into();
        self.task = Some(spawn_folder_stop(async move {
            let _lock = crate::folder_move::lock(&state)?;
            match next {
                Next::Interrupt(turns) => {
                    for (key, turn) in turns {
                        let attempt = find_attempt(&mut attempts, &key);
                        let target = &attempt.target;
                        let _ = progress.send("Interrupting a reviewed turn…".into());
                        match codex_release::interrupt_reviewed(
                            &target.source.binary,
                            &target.source.config(),
                            &target.session,
                            &turn,
                        )
                        .await
                        {
                            Ok(interrupted) => {
                                let mut target = target.clone();
                                if interrupted {
                                    let refresh = codex_release::refresh_reviewed_session(
                                        &target.source.binary,
                                        &target.source.config(),
                                        &mut target.session,
                                    )
                                    .await;
                                    if let Err(error) = refresh {
                                        attempt.fail(format!("Turn interrupted. {error}"));
                                        continue;
                                    }
                                }
                                attempt.refresh(inspect(target, &managed, true).await);
                                let message = if interrupted {
                                    "Turn interrupted."
                                } else {
                                    "The turn already ended."
                                };
                                attempt.note(message);
                            }
                            Err(error) => attempt.fail(error),
                        }
                    }
                }
                Next::Cleanup {
                    commands,
                    terminals,
                } => {
                    for (key, commands) in commands {
                        let attempt = find_attempt(&mut attempts, &key);
                        let target = &attempt.target;
                        let _ = progress.send("Stopping reviewed background commands…".into());
                        match codex_release::stop_reviewed_commands(&target.source.binary, &target.source.config(), &target.session, &commands).await {
                            Ok(()) => {
                                attempt.refresh(inspect(target.clone(), &managed, true).await);
                                attempt.note("Reviewed background commands cleared.");
                                if matches!(attempt.result, Ok(ReleaseOutcome::Terminals(_))) {
                                    attempt.fail("Background commands changed. Review them again.".into());
                                }
                            }
                            Err(error) => attempt.fail(format!("Command stop could not be verified or completed. {error} Some commands may already have stopped.")),
                        }
                    }
                    for candidate in terminals {
                        retry_after_close(
                            &mut attempts,
                            candidate,
                            &mut managed,
                            &requests,
                            &progress,
                        )
                        .await;
                    }
                }
                Next::Expand(targets) => {
                    for target in targets {
                        if !attempts
                            .iter()
                            .any(|attempt| attempt.target.session.key == target.session.key)
                        {
                            attempts.push(inspect(target, &managed, false).await);
                        }
                    }
                }
            }
            Ok(attempts)
        }));
    }

    pub(crate) fn tracks_terminal(&self, id: u64) -> bool {
        self.closer.tracks_terminal(id)
    }

    pub(crate) fn poll_terminals(&mut self, manager: &mut Manager, exits: &[ExitNotice]) {
        self.closer.poll_terminals(manager, exits);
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
        let mut next = None;
        let mut attempts = Vec::new();
        let dialog = match result {
            Ok(Ok(completed)) => {
                attempts = completed;
                next = next_action(&attempts, &manager.borrow());
                results_dialog(&attempts, next.as_ref())
            }
            Ok(Err(error)) => ErrorDialog::new(
                "Could not stop session",
                "Could not start the stop operation.",
                error,
            ),
            Err(error) => ErrorDialog::new(
                "Could not stop session",
                "The stop operation ended early.",
                error.to_string(),
            ),
        };
        self.close_review = None;
        self.page = Page::Report(Box::new(Report {
            dialog,
            attempts,
            next,
        }));
        true
    }
}

fn spawn_folder_stop(
    operation: impl std::future::Future<Output = Result<Vec<Attempt>, String>> + Send + 'static,
) -> JoinHandle<Result<Vec<Attempt>, String>> {
    tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(60), operation)
            .await
            .unwrap_or_else(|_| {
                Err("Stop deadline reached. Review remaining sessions before retrying.".into())
            })
    })
}

impl Drop for Modal {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

struct TerminalCloser {
    close_requests: mpsc::UnboundedReceiver<CloseRequest>,
    closing: Option<Closing>,
}

impl TerminalCloser {
    fn new() -> Self {
        Self {
            close_requests: mpsc::unbounded_channel().1,
            closing: None,
        }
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
                    Err("Tracr could not verify that the session stopped.".into())
                } else if !manager.session_terminals(&closing.key).is_empty() {
                    Err("Another client opened during the stop operation. Review the session again.".into())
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
            snapshot,
            reply,
            expires,
        } = request;
        if reply.is_closed() || tokio::time::Instant::now() >= expires {
            return;
        }
        let current = manager.session_terminals(&key);
        if current.len() != terminals.len()
            || !current.iter().all(|terminal| terminals.contains(terminal))
        {
            let _ = reply.send(Err("The open session changed. Review it again.".into()));
            return;
        }
        let result = if let Some(snapshot) = snapshot {
            let now: family::TerminalSnapshot = manager
                .stop_terminals()
                .into_iter()
                .filter(|(key, _, _)| snapshot.keys.contains(key))
                .collect();
            if now != snapshot.scoped {
                Err("The affected managed terminals changed.".into())
            } else if snapshot.single_chat
                && let [terminal] = terminals.as_slice()
                && terminal.group_pid.is_none()
                && let [proof] = snapshot.groups.as_slice()
                && &proof.terminal == terminal
            {
                manager.close_legacy_writer(&key, &snapshot.home, proof)
            } else if snapshot.groups.len() == terminals.len()
                && terminals
                    .iter()
                    .all(|terminal| terminal.group_pid.is_some())
            {
                manager.close_verified(&key, &snapshot.home, &snapshot.groups)
            } else if snapshot.groups.is_empty()
                && snapshot.keys.iter().all(|key| {
                    matches!(
                        crate::providers::codex_standalone::exact_writer(
                            &snapshot.home,
                            &key.native_id
                        ),
                        Ok(None)
                    )
                })
            {
                manager
                    .close_session_terminals(&key, &terminals)
                    .map_err(|_| "The open session changed.".to_owned())
            } else {
                Err("Terminal host update required to verify this writer.".into())
            }
        } else {
            manager
                .close_session_terminals(&key, &terminals)
                .map_err(|_| "The open session changed.".to_owned())
        };
        match result {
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
            Err(reason) => {
                let _ = reply.send(Err(reason));
            }
            _ => {
                let _ = reply.send(Err(
                    "The open session changed or Tracr could not request a stop. Review it again."
                        .into(),
                ));
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StopStatus {
    Progress(String),
    Stopped,
    Failed(String),
}

pub(crate) type StopUpdate = (SessionSummary, StopStatus);

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub struct SingleStop {
    _cancel: AbortOnDrop,
    pub(crate) session: SessionSummary,
    progress: mpsc::UnboundedReceiver<StopUpdate>,
    pub(crate) released: Vec<SessionKey>,
    closer: TerminalCloser,
    terminals: tokio::sync::watch::Sender<family::TerminalSnapshot>,
    task: JoinHandle<Result<SingleOutcome, String>>,
}

impl SingleStop {
    pub(crate) fn reviewed(
        state: PathBuf,
        target: SessionTarget,
        manager: &Manager,
        approved: Option<StopPlan>,
    ) -> Self {
        let session = target.session.clone();
        let (terminals, live) = tokio::sync::watch::channel(manager.stop_terminals());
        let live = family::StopTerminals {
            snapshot: live,
            host_pid: manager.stop_host_pid(),
        };
        let (requests, close_requests) = mpsc::unbounded_channel();
        let (progress, receiver) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let _lock = crate::folder_move::lock(&state)?;
            let mut completed = Vec::new();
            let mut reporter = family::Reporter::new(target.session.clone(), progress);
            tokio::time::timeout(
                Duration::from_secs(60),
                family::stop(
                    state,
                    target,
                    approved,
                    &live,
                    &requests,
                    &mut reporter,
                    &mut completed,
                ),
            )
            .await
            .unwrap_or_else(|_| Err("Stop deadline reached.".into()))
            .map_err(|reason| {
                reporter.incomplete(&reason);
                if completed.is_empty() {
                    reason
                } else {
                    format!("{reason} {}", completed.join(" "))
                }
            })
        });
        Self {
            _cancel: AbortOnDrop(task.abort_handle()),
            session,
            terminals,
            progress: receiver,
            released: Vec::new(),
            closer: TerminalCloser {
                close_requests,
                closing: None,
            },
            task,
        }
    }

    pub(crate) fn tracks_terminal(&self, id: u64) -> bool {
        self.closer.tracks_terminal(id)
    }

    pub(crate) fn poll(&mut self, manager: &mut Manager, exits: &[ExitNotice]) -> bool {
        self.terminals.send_if_modified(|old| {
            let next = manager.stop_terminals();
            if *old == next {
                false
            } else {
                *old = next;
                true
            }
        });
        self.closer.poll_terminals(manager, exits);
        !self.progress.is_empty() || self.task.is_finished()
    }

    pub(crate) fn updates(&mut self) -> impl Iterator<Item = StopUpdate> + '_ {
        std::iter::from_fn(|| {
            let (session, status) = self.progress.try_recv().ok()?;
            match &status {
                StopStatus::Stopped => self.released.push(session.key.clone()),
                StopStatus::Failed(_) => self.released.retain(|key| key != &session.key),
                _ => {}
            }
            Some((session, status))
        })
    }

    pub(crate) fn finished(&self) -> bool {
        self.task.is_finished()
    }

    pub(crate) async fn result(&mut self) -> Result<SingleOutcome, String> {
        (&mut self.task).await.map_err(|error| error.to_string())?
    }
}

fn confirm_buttons(label: &'static str) -> [Button<Action>; 2] {
    [
        CLOSE_BUTTONS[0],
        Button {
            label,
            ..CLOSE_BUTTONS[1]
        },
    ]
}

fn managed_sessions(manager: &Manager) -> HashSet<SessionKey> {
    manager
        .open_terminals()
        .filter_map(|terminal| manager.conversation_key(terminal).cloned())
        .collect()
}

impl Attempt {
    fn new(target: SessionTarget, result: Result<ReleaseOutcome, String>) -> Self {
        Self {
            target,
            result,
            follow_up: None,
            turn: None,
            family: Vec::new(),
            blocked: false,
        }
    }

    fn note(&mut self, message: &str) {
        self.follow_up = Some(match self.follow_up.take() {
            Some(previous) => format!("{previous} {message}"),
            None => message.into(),
        });
    }

    fn refresh(&mut self, mut current: Self) {
        if let Some(previous) = self.follow_up.take() {
            let latest = current.follow_up.replace(previous);
            if let Some(latest) = latest {
                current.note(&latest);
            }
        }
        *self = current;
    }

    fn fail(&mut self, error: String) {
        self.note(&error);
        self.blocked = true;
    }
}

fn find_attempt<'a>(attempts: &'a mut [Attempt], key: &SessionKey) -> &'a mut Attempt {
    attempts
        .iter_mut()
        .find(|attempt| attempt.target.session.key == *key)
        .expect("reviewed session")
}

fn describe_key(attempts: &[Attempt], key: &SessionKey) -> String {
    describe(
        &attempts
            .iter()
            .find(|attempt| attempt.target.session.key == *key)
            .expect("reviewed session")
            .target,
    )
}

async fn inspect(
    target: SessionTarget,
    managed: &HashSet<SessionKey>,
    try_release: bool,
) -> Attempt {
    let binary = &target.source.binary;
    let source = target.source.config();
    let mut turn = None;
    let result = match codex_release::inspect_live_work(binary, &source, &target.session).await {
        Ok(LiveWork::Unloaded) => Ok(ReleaseOutcome::AlreadyUnloaded),
        Ok(LiveWork::Active(active)) => {
            turn = Some(active);
            Ok(ReleaseOutcome::Busy)
        }
        Ok(LiveWork::Idle(commands)) if !commands.is_empty() => {
            Ok(ReleaseOutcome::Terminals(Blocker::Commands(commands)))
        }
        Ok(LiveWork::Idle(_))
            if try_release
                && !target.session.archived
                && !managed.contains(&target.session.key) =>
        {
            release(&target).await
        }
        Ok(LiveWork::Idle(_)) => Ok(ReleaseOutcome::StillLoaded),
        Err(error) => Err(error),
    };
    let result = if matches!(
        result,
        Ok(ReleaseOutcome::AlreadyUnloaded | ReleaseOutcome::Released)
    ) {
        if managed.contains(&target.session.key) {
            Ok(ReleaseOutcome::StillLoaded)
        } else {
            match passive_release_result(&target).await {
                Ok(ReleaseOutcome::AlreadyUnloaded) => result,
                other => other,
            }
        }
    } else {
        result
    };
    let mut follow_up = None;
    let family = if matches!(
        result,
        Ok(ReleaseOutcome::Released | ReleaseOutcome::AlreadyUnloaded)
    ) || result.is_err()
    {
        Vec::new()
    } else {
        match codex_release::terminal_close_scope(binary, &source, &target.session, managed).await {
            Ok(sessions) => sessions
                .into_iter()
                .map(|session| SessionTarget {
                    source: target.source.clone(),
                    session,
                })
                .collect(),
            Err(error) => {
                follow_up = Some(format!(
                    "Could not verify which chats would be affected. {error}"
                ));
                Vec::new()
            }
        }
    };
    Attempt {
        target,
        result,
        follow_up,
        turn,
        family,
        blocked: false,
    }
}

fn next_action(attempts: &[Attempt], manager: &Manager) -> Option<Next> {
    let eligible: Vec<_> = attempts.iter().filter(|attempt| !attempt.blocked).collect();
    let turns: Vec<_> = eligible
        .iter()
        .filter_map(|attempt| Some((attempt.target.session.key.clone(), attempt.turn.clone()?)))
        .collect();
    if !turns.is_empty() {
        return Some(Next::Interrupt(turns));
    }

    let found = |key: &SessionKey| {
        attempts
            .iter()
            .find(|attempt| &attempt.target.session.key == key)
    };
    let mut terminals = Vec::new();
    let mut roots = HashSet::new();
    let mut expansion = Vec::new();
    let mut extra = HashSet::new();
    for attempt in &eligible {
        let Some(root) = attempt.family.first() else {
            continue;
        };
        let key = &root.session.key;
        if !roots.insert(key.clone())
            || found(key).is_some_and(|parent| {
                matches!(
                    parent.result,
                    Ok(ReleaseOutcome::Released | ReleaseOutcome::AlreadyUnloaded)
                )
            })
        {
            continue;
        }
        if attempt.family.iter().any(|target| {
            found(&target.session.key).is_some_and(|other| other.blocked || other.result.is_err())
        }) {
            continue;
        }
        let listed = manager.session_terminals(key);
        if listed.is_empty() || listed.iter().any(|terminal| !terminal.owned) {
            continue;
        }
        let mut complete = true;
        for related in &attempt.family {
            let related_key = &related.session.key;
            if found(related_key).is_none() {
                if extra.insert(related_key.clone()) {
                    expansion.push(related.clone());
                }
                complete = false;
            }
        }
        if complete {
            terminals.push(CloseCandidate {
                key: key.clone(),
                terminals: listed,
            });
        }
    }
    let commands: Vec<_> = eligible
        .iter()
        .filter_map(|attempt| match &attempt.result {
            Ok(ReleaseOutcome::Terminals(Blocker::Commands(commands))) => {
                Some((attempt.target.session.key.clone(), commands.clone()))
            }
            _ => None,
        })
        .collect();
    if !commands.is_empty() || !terminals.is_empty() {
        Some(Next::Cleanup {
            commands,
            terminals,
        })
    } else if !expansion.is_empty() {
        Some(Next::Expand(expansion))
    } else {
        None
    }
}

fn results_dialog(attempts: &[Attempt], next: Option<&Next>) -> ErrorDialog {
    let mut body = String::new();
    for attempt in attempts {
        let message = if let Some(turn) = &attempt.turn {
            format!(
                "{} · turn {}",
                turn.status.label().unwrap_or("Active"),
                turn.id
            )
        } else if let Some(root) = attempt
            .family
            .first()
            .filter(|root| root.session.key != attempt.target.session.key)
        {
            match attempt.result {
                Ok(ReleaseOutcome::SideChat(_)) => format!(
                    "This session is a side chat. Parent: {}.",
                    root.session.title
                ),
                Ok(ReleaseOutcome::Spawned) => {
                    format!("This session was spawned by {}.", root.session.title)
                }
                _ => result_text(&attempt.result),
            }
        } else {
            result_text(&attempt.result)
        };
        let _ = writeln!(
            body,
            "{}\n{}",
            describe(&attempt.target),
            safe_text(&message)
        );
        if let Some(follow_up) = &attempt.follow_up {
            let _ = writeln!(body, "{}", safe_text(follow_up));
        }
        if let Ok(ReleaseOutcome::Terminals(Blocker::Commands(commands))) = &attempt.result {
            for command in commands {
                let _ = writeln!(
                    body,
                    "  {} · {}",
                    safe_text(&command.command),
                    safe_text(&command.cwd)
                );
            }
        }
        body.push('\n');
    }
    let mut dialog = ErrorDialog::information("Stop results", body);
    if let Some(next) = next {
        dialog.set_follow_up(next.label());
    }
    dialog
}

async fn retry_after_close(
    attempts: &mut [Attempt],
    candidate: CloseCandidate,
    managed: &mut HashSet<SessionKey>,
    requests: &mpsc::UnboundedSender<CloseRequest>,
    progress: &mpsc::UnboundedSender<String>,
) {
    let key = candidate.key.clone();
    let parent_index = attempts
        .iter()
        .position(|attempt| attempt.target.session.key == key)
        .expect("reviewed parent");
    let approved: Vec<_> = attempts
        .iter()
        .filter(|attempt| !attempt.blocked && attempt.result.is_ok())
        .map(|attempt| attempt.target.session.clone())
        .collect();
    let _ = progress.send("Checking the reviewed session and related chats…".into());
    let parent = &mut attempts[parent_index];
    if parent.blocked
        || matches!(
            parent.result,
            Ok(ReleaseOutcome::Released | ReleaseOutcome::AlreadyUnloaded)
        )
    {
        return;
    }
    if let Err(error) = close_parent(&parent.target, candidate, &approved, requests, progress).await
    {
        parent.fail(error);
        return;
    }
    managed.remove(&key);
    parent.refresh(inspect(parent.target.clone(), managed, true).await);
    parent.note("Tracr stopped its Codex client.");
    let scoped: HashSet<_> = attempts
        .iter()
        .filter(|attempt| {
            attempt
                .family
                .first()
                .is_some_and(|root| root.session.key == key && attempt.target.session.key != key)
        })
        .map(|attempt| attempt.target.session.key.clone())
        .collect();
    for attempt in attempts
        .iter_mut()
        .filter(|attempt| scoped.contains(&attempt.target.session.key))
    {
        attempt.family.clear();
        if let Ok(ReleaseOutcome::SideChat(parent_id)) = &attempt.result {
            attempt.note(&check_side_chat(&attempt.target, parent_id).await);
        } else {
            attempt.result = passive_release_result(&attempt.target).await;
        }
    }
}

async fn close_parent(
    parent: &SessionTarget,
    candidate: CloseCandidate,
    approved: &[SessionSummary],
    requests: &mpsc::UnboundedSender<CloseRequest>,
    progress: &mpsc::UnboundedSender<String>,
) -> Result<(), String> {
    codex_release::verify_terminal_close(
        &parent.source.binary,
        &parent.source.config(),
        &parent.session,
        approved,
    )
    .await
    .map_err(|error| format!("Session left open. {error}"))?;
    let _ = progress.send("Closing managed terminal…".into());
    request_close(candidate, None, requests).await
}

async fn request_close(
    candidate: CloseCandidate,
    snapshot: Option<CloseSnapshot>,
    requests: &mpsc::UnboundedSender<CloseRequest>,
) -> Result<(), String> {
    let (reply, result) = oneshot::channel();
    requests
        .send(CloseRequest {
            expires: tokio::time::Instant::now() + Duration::from_secs(8),
            candidate,
            snapshot,
            reply,
        })
        .map_err(|_| "Tracr could not request a stop.".to_owned())?;
    tokio::time::timeout(Duration::from_secs(8), result)
        .await
        .map_err(|_| "Tracr did not verify that the session stopped in time.".to_owned())?
        .map_err(|_| "Tracr did not receive the stop result.".to_owned())?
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
        Ok(false) => "Side chat stopped with the parent session.".into(),
        Ok(true) => "Side chat is still loaded. Close it in its parent Codex session.".into(),
        Err(error) => format!("Could not verify side chat status. {error}"),
    }
}

async fn passive_release_result(target: &SessionTarget) -> Result<ReleaseOutcome, String> {
    let source = target.source.config();
    let key = target.session.key.clone();
    if crate::providers::codex_standalone::exact_writer(&source.home, &key.native_id)?.is_some() {
        return Ok(ReleaseOutcome::StillLoaded);
    }
    match codex_release::inspect_live_work(
        &target.source.binary,
        &target.source.config(),
        &target.session,
    )
    .await?
    {
        LiveWork::Unloaded => Ok(ReleaseOutcome::AlreadyUnloaded),
        _ => Ok(ReleaseOutcome::StillLoaded),
    }
}

fn describe(target: &SessionTarget) -> String {
    let directory = target
        .session
        .cwd
        .as_deref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "Folder unknown".into());
    format!(
        "{}\n  {} · Codex home {}",
        safe_text(&target.session.title),
        safe_text(&directory),
        safe_text(&target.source.home.display().to_string()),
    )
}

async fn release(target: &SessionTarget) -> Result<ReleaseOutcome, String> {
    if target.session.parent_key().is_some() {
        return codex_release::release_session_idle(
            &target.source.binary,
            &target.source.config(),
            &target.session,
            true,
        )
        .await;
    }
    codex_release::release_standalone_idle(
        &target.source.binary,
        &target.source.config(),
        &target.session,
    )
    .await
}

fn result_text(result: &Result<ReleaseOutcome, String>) -> String {
    match result {
        Ok(ReleaseOutcome::Released) => "Stopped.".into(),
        Ok(ReleaseOutcome::AlreadyUnloaded) => "Already stopped.".into(),
        Ok(ReleaseOutcome::StillLoaded) => {
            "This session is still loaded. If open elsewhere, close it there.".into()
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
            "Background commands are running. Review them before retrying.".into()
        }
        Ok(ReleaseOutcome::Terminals(Blocker::Unavailable(error))) => {
            format!("Could not verify background commands. {error}")
        }
        Ok(ReleaseOutcome::Unavailable) => "Could not connect to the shared Codex server.".into(),
        Err(error) => format!("Could not stop the session. {error}"),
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
        let mut modal = TerminalCloser::new();
        let (reply, mut result) = oneshot::channel();
        modal.close(
            CloseRequest {
                expires: tokio::time::Instant::now() + Duration::from_secs(8),
                snapshot: None,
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
                .contains("open session changed")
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
        for expired in [true, false] {
            let (reply, mut receiver) = oneshot::channel();
            let mut expires = tokio::time::Instant::now();
            if !expired {
                receiver.close();
                expires += Duration::from_secs(8);
            }
            modal.close(
                CloseRequest {
                    expires,
                    candidate: candidate.clone(),
                    snapshot: None,
                    reply,
                },
                &mut manager,
            );
            assert!(modal.closing.is_none());
            assert!(manager.open_terminals().all(|t| !t.is_closing()));
        }
        let (reply, _result) = oneshot::channel();
        modal.close(
            CloseRequest {
                expires: tokio::time::Instant::now() + Duration::from_secs(8),
                candidate,
                snapshot: None,
                reply,
            },
            &mut manager,
        );
        assert!(modal.closing.is_some());
        for terminal in manager.open_terminals() {
            assert_eq!(
                terminal.is_closing(),
                terminal.key.as_ref() == Some(&selected)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn host_closes_a_verified_client_without_signaling_its_shared_daemon() {
        use crate::providers::codex_standalone::{exact_writer, group_writers};
        use std::os::fd::AsRawFd;
        let mut manager = Manager::default();
        let home = tempfile::tempdir().unwrap();
        let control = home.path().join("app-server-control");
        std::fs::create_dir(&control).unwrap();
        let directory = std::fs::File::open(&control).unwrap();
        let _daemon = std::os::unix::net::UnixListener::bind(format!(
            "/proc/self/fd/{}/app-server-control.sock",
            directory.as_raw_fd()
        ))
        .unwrap();
        std::fs::create_dir(home.path().join("thread-writer-locks")).unwrap();
        let lock =
            std::fs::File::create(home.path().join("thread-writer-locks/selected.lock")).unwrap();
        // SAFETY: this test owns the live descriptor throughout the check.
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        let selected = key("selected");
        manager
            .launch(
                &LaunchCommand {
                    executable: "/usr/bin/sleep".into(),
                    args: vec!["30".into()],
                    cwd: home.path().into(),
                    env: vec![],
                },
                Some(selected.clone()),
                "selected".into(),
            )
            .unwrap();
        let handle = manager.session_terminals(&selected).remove(0);
        let group = group_writers(home.path(), handle.group_pid.unwrap()).unwrap();
        assert!(group.conversations.is_empty());
        let proof = crate::terminal_host::ReviewedProcess {
            terminal: handle,
            observed_threads: Vec::new(),
            writers: group,
        };
        let (changed, closed) = manager.host_close_verified(&selected, home.path(), &[proof]);
        assert!(!changed);
        assert_eq!(closed.len(), 1);
        assert!(manager.open_terminals().next().unwrap().is_closing());
        assert_eq!(
            exact_writer(home.path(), "selected").unwrap().unwrap().pid,
            std::process::id()
        );
        // SAFETY: release before concurrent child processes can retain the lock.
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) }, 0);
    }

    #[test]
    fn host_leaves_the_reviewed_group_open_when_a_new_writer_joins() {
        use crate::providers::codex_standalone::{exact_writer, group_writers};
        let mut manager = Manager::default();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("thread-writer-locks")).unwrap();
        let selected = key("selected");
        // Both flocks and the PTY belong to one process group. The second lock
        // appears after review, without a change of terminal ID or title.
        manager.launch(&LaunchCommand {
            executable: "/usr/bin/python3".into(),
            args: vec!["-c".into(), "import fcntl, pathlib, time\na=open('thread-writer-locks/selected.lock','w'); fcntl.flock(a,fcntl.LOCK_EX); pathlib.Path('ready').touch()\nwhile not pathlib.Path('advance').exists(): time.sleep(.01)\nb=open('thread-writer-locks/side.lock','w'); fcntl.flock(b,fcntl.LOCK_EX); pathlib.Path('changed').touch(); time.sleep(30)".into()],
            cwd: home.path().into(), env: vec![]
        }, Some(selected.clone()), "selected".into()).unwrap();
        let wait = |marker: &str| {
            let started = std::time::Instant::now();
            while !home.path().join(marker).exists() {
                assert!(started.elapsed() < Duration::from_secs(3));
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait("ready");
        let handle = manager.session_terminals(&selected).remove(0);
        let pid = handle.group_pid.unwrap();
        let group = group_writers(home.path(), pid).unwrap();
        let proof = crate::terminal_host::ReviewedProcess {
            terminal: handle,
            observed_threads: Vec::new(),
            writers: group,
        };
        std::fs::write(home.path().join("advance"), "").unwrap();
        wait("changed");
        let (changed, _) = manager.host_close_verified(&selected, home.path(), &[proof]);
        assert!(changed);
        assert!(!manager.open_terminals().next().unwrap().is_closing());
        assert_eq!(exact_writer(home.path(), "side").unwrap().unwrap().pid, pid);
    }

    #[test]
    fn unverified_terminal_exit_blocks_release_retry() {
        let mut modal = TerminalCloser::new();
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
                .contains("could not verify that the session stopped")
        );
        assert!(modal.closing.is_none());
    }
}
