use crate::{
    browser::safe_text,
    error_dialog::ErrorDialog,
    modal::{self, Button, CachedBody},
    providers::{codex_release, codex_release::ReleaseOutcome, codex_terminals::Blocker},
    tui::Action,
    worktree_discard::SessionTarget,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{Frame, widgets::Paragraph};
use std::{cell::Cell, fmt::Write, path::PathBuf};
use tokio::{sync::mpsc, task::JoinHandle};

const BUTTONS: [Button<Action>; 2] = [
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

pub struct Modal {
    state: PathBuf,
    targets: Vec<SessionTarget>,
    folder: bool,
    body: CachedBody,
    focus: usize,
    scroll: u16,
    scroll_limit: Cell<u16>,
    status: String,
    progress: mpsc::UnboundedReceiver<usize>,
    task: Option<JoinHandle<Result<String, String>>>,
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
            body: CachedBody::new(body),
            focus: 0,
            scroll: 0,
            scroll_limit: Cell::new(0),
            status: String::new(),
            progress: mpsc::unbounded_channel().1,
            task: None,
        }
    }

    pub(crate) fn key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::Continue;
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
            KeyCode::Esc => return Action::CloseIdleRelease,
            KeyCode::Tab | KeyCode::BackTab => {
                modal::cycle(&mut self.focus, &[true, true], key.code == KeyCode::BackTab);
            }
            _ => return modal::activate(key, &BUTTONS, self.focus).unwrap_or(Action::Continue),
        }
        Action::Continue
    }

    pub(crate) fn draw(&self, frame: &mut Frame<'_>) {
        let title = if self.folder {
            "Release idle sessions"
        } else {
            "Release idle session"
        };
        let inner = modal::shell(frame, title, 78, 24);
        let regions = modal::regions(inner);
        self.scroll_limit
            .set(self.body.draw(frame, regions.body, self.scroll));
        frame.render_widget(Paragraph::new(self.status.as_str()), regions.status);
        if !self.executing() {
            modal::buttons(frame, regions.actions, &BUTTONS, Some(self.focus));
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
            let mut report = String::new();
            for (index, target) in targets.iter().enumerate() {
                let _ = progress.send(index + 1);
                let message = release(target).await;
                let _ = writeln!(report, "{}\n{}\n", describe(target), safe_text(&message));
            }
            Ok(report)
        }));
    }

    pub(crate) fn executing(&self) -> bool {
        self.task.is_some()
    }

    pub(crate) fn ready(&self) -> bool {
        !self.progress.is_empty() || self.task.as_ref().is_some_and(JoinHandle::is_finished)
    }

    pub(crate) async fn tick(&mut self) -> Option<ErrorDialog> {
        while let Ok(current) = self.progress.try_recv() {
            self.status = format!("Releasing idle sessions… {current}/{}", self.targets.len());
        }
        if !self.task.as_ref().is_some_and(JoinHandle::is_finished) {
            return None;
        }
        let task = self.task.take().expect("finished release task");
        let report = match task.await {
            Ok(Ok(report)) => ErrorDialog::information("Idle release results", report),
            Ok(Err(error)) => {
                ErrorDialog::new("Idle release failed", "Could not start release.", error)
            }
            Err(error) => ErrorDialog::new(
                "Idle release failed",
                "The release task stopped early.",
                error.to_string(),
            ),
        };
        Some(report)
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

async fn release(target: &SessionTarget) -> String {
    match codex_release::release_reviewed_idle(
        &target.source.binary,
        &target.source.config(),
        &target.session,
    )
    .await
    {
        Ok(ReleaseOutcome::Released) => "Released.".into(),
        Ok(ReleaseOutcome::AlreadyUnloaded) => "Already unloaded.".into(),
        Ok(ReleaseOutcome::StillLoaded) => {
            "Still loaded in Codex. If the session is open in a client, close it and retry.".into()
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
