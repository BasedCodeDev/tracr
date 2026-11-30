use super::{View, open_session_terminal};
use crate::{
    browser::{Browser, Update},
    checkout_preview::Owner,
    domain::{RuntimeStatus, SessionKey},
    git_discovery::Outcome,
    inline_terminal::{Manager, Session, Submission},
    providers::codex::{LatestTurn, TurnState, latest_turn},
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

use tokio::task::JoinHandle;

const HISTORY_LIMIT: usize = 2;
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(6);
const WAITING_REFRESH_GRACE: Duration = Duration::from_secs(4);
pub(super) const ENABLED_LABEL: &str = "Attention mode on";

#[derive(Default)]
pub struct Attention {
    sessions: BTreeMap<SessionKey, SessionAttention>,
    notice: Option<(Instant, &'static str)>,
    pub(super) enabled: bool,
    handoff: Option<Handoff>,
    focus: Option<FocusedItem>,
    reviewed: BTreeMap<SessionKey, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control {
    Exit,
    Done,
    Preview,
}

struct FocusedItem {
    owner: Owner,
    review: bool,
    turn: Option<String>,
}

struct Handoff {
    terminal: u64,
    key: SessionKey,
    source: usize,
    submitted: Instant,
    terminal_after: Option<u64>,
    legacy_terminal_was_resting: bool,
    shared_was_resting: bool,
    standalone_was_resting: bool,
    confirmed: Option<Instant>,
}

impl Handoff {
    fn hosted_started(&self, status: Option<RuntimeStatus>, started_at: Option<u64>) -> bool {
        match (started_at, self.terminal_after) {
            (Some(report), Some(submission)) => report > submission,
            // Older hosts can confirm an edge from the resting state seen
            // before the input request to Running in a subsequent poll.
            (None, Some(_)) => {
                self.legacy_terminal_was_resting && status == Some(RuntimeStatus::Running)
            }
            _ => false,
        }
    }
}

fn resting(status: RuntimeStatus) -> bool {
    matches!(status, RuntimeStatus::Idle | RuntimeStatus::Waiting { .. })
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
    waiting_refresh_until: Option<Instant>,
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
            waiting_refresh_until: None,
        }
    }

    fn observe(&mut self, status: RuntimeStatus, now: Instant) {
        if self.status == status {
            return;
        }
        self.waiting_refresh_until = None;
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
    pub(super) fn in_queue(&self) -> bool {
        self.enabled && self.focus.is_none()
    }

    pub(super) fn reviewing(&self) -> bool {
        self.enabled && self.focus.as_ref().is_some_and(|item| item.review)
    }

    pub(super) fn cancel_handoff(&mut self) -> bool {
        self.handoff.take().is_some()
    }

    pub(super) fn submitted(
        &mut self,
        browser: &Browser,
        terminals: &Manager,
        submission: Submission,
    ) {
        if !self.enabled {
            return;
        }
        let Some((key, terminal)) =
            focused_codex(browser, terminals).filter(|(_, terminal)| terminal.writable())
        else {
            return;
        };
        let shared = browser.live_status(key).map(|(_, status)| status);
        let standalone = browser.standalone_status(key);
        let hosted = terminal.codex_activity;
        let statuses = [shared, hosted, standalone];
        if !statuses.into_iter().flatten().any(resting) {
            if !statuses.contains(&Some(RuntimeStatus::Running)) {
                self.notice = Some((
                    Instant::now() + Duration::from_secs(4),
                    "Could not read Codex status. Staying in this session.",
                ));
            }
            return;
        }
        let Some(source) = browser
            .specs
            .iter()
            .position(|spec| spec.creation_source_id() == Some(&key.source_id))
        else {
            return;
        };
        self.notice = None;
        self.handoff = Some(Handoff {
            terminal: terminal.id,
            key: key.clone(),
            source,
            submitted: submission.started,
            terminal_after: submission.monotonic_ns,
            legacy_terminal_was_resting: hosted.is_some_and(resting),
            shared_was_resting: shared != Some(RuntimeStatus::Running),
            standalone_was_resting: standalone != Some(RuntimeStatus::Running),
            confirmed: None,
        });
    }

    pub(super) fn observe_live(&mut self, generation: u64, update: &Update) {
        let Some(handoff) = &mut self.handoff else {
            return;
        };
        let (observed_generation, source, started, status, standalone) = match update {
            Update::Live {
                generation,
                source,
                poll_started,
                statuses,
                error: None,
                ..
            } => (
                *generation,
                *source,
                *poll_started,
                statuses.get(&handoff.key).copied(),
                false,
            ),
            Update::StandaloneLive {
                generation,
                source,
                poll_started,
                threads,
                ..
            } => (
                *generation,
                *source,
                *poll_started,
                threads.get(&handoff.key).map(|(status, _)| *status),
                true,
            ),
            _ => return,
        };
        if observed_generation != generation
            || source != handoff.source
            || started <= handoff.submitted
        {
            return;
        }
        let was_resting = if standalone {
            &mut handoff.standalone_was_resting
        } else {
            &mut handoff.shared_was_resting
        };
        if !*was_resting {
            *was_resting = status.is_some_and(resting);
            return;
        }
        if status == Some(RuntimeStatus::Running) {
            handoff.confirmed = Some(
                handoff
                    .confirmed
                    .map_or(started, |earlier| earlier.max(started)),
            );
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
        let focused = focused_codex(browser, terminals).filter(|(key, terminal)| {
            terminal.id == handoff.terminal && **key == handoff.key && terminal.writable()
        });
        if !interactive || focused.is_none() {
            self.cancel_handoff();
            return false;
        }
        focused.is_some_and(|(_, terminal)| {
            handoff.hosted_started(terminal.codex_activity, terminal.codex_started_at)
        }) || handoff
            .confirmed
            .is_some_and(|confirmed| confirmed > handoff.submitted)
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

pub(super) fn poll_focus(browser: &Browser, view: &mut View) -> bool {
    if view
        .attention
        .handoff
        .as_ref()
        .is_some_and(|handoff| handoff.submitted.elapsed() >= HANDOFF_TIMEOUT)
    {
        view.attention.cancel_handoff();
        view.attention.notice = Some((
            Instant::now() + Duration::from_secs(4),
            "Could not confirm Codex started. Staying in this session.",
        ));
        return true;
    }
    if let Some(item) = &view.attention.focus
        && !view
            .checkout_preview_owner(browser)
            .is_some_and(|owner| owner == item.owner && owner.folder.is_dir())
    {
        advance(view);
        return true;
    }
    let attention = &mut view.attention;
    if let Some(item) = &mut attention.focus
        && item.review
        && item.turn.is_none()
        && let Some(turn) = latest_review(&attention.sessions, &item.owner)
    {
        item.turn = Some(turn);
        return true;
    }
    false
}

fn latest_review(
    sessions: &BTreeMap<SessionKey, SessionAttention>,
    owner: &Owner,
) -> Option<String> {
    let session = sessions.get(owner.key.as_ref()?)?;
    (session.rank()?.0 == Priority::Review)
        .then(|| session.latest.clone())
        .flatten()
}

fn active_title(browser: &Browser, view: &View) -> String {
    let terminals = view.terminals.borrow();
    terminals
        .open_terminals()
        .find(|terminal| Some(terminal.id) == terminals.active)
        .map_or_else(String::new, |terminal| {
            terminals.display_title(terminal, browser)
        })
}

fn preview_has_control(view: &View) -> bool {
    view.checkout_preview.has_dialog()
        || view.checkout_preview.preparing_review()
        || view
            .checkout_preview
            .owns_review(view.terminals.borrow().active)
}

pub(super) fn revision_prompt(view: &View) -> bool {
    view.attention.reviewing() && view.terminal_focused() && !preview_has_control(view)
}

pub(super) fn holds_terminal(view: &View) -> bool {
    view.attention.in_queue() || view.checkout_preview.preparing_review()
}

pub(super) fn shows_modal(view: &View) -> bool {
    holds_terminal(view)
        || view.checkout_preview.has_dialog()
        || view
            .checkout_preview
            .shows_review(view.terminals.borrow().active)
}

pub(super) fn displayed_review(view: &View) -> Option<u64> {
    let item = view.attention.focus.as_ref()?;
    (view.attention.enabled && item.review).then_some(item.owner.id)
}

pub(super) fn draw_focus(
    frame: &mut Frame<'_>,
    browser: &Browser,
    view: &View,
    hits: &mut super::mouse::HitMap,
) {
    use super::mouse::Target;
    let attention = &view.attention;
    let title = active_title(browser, view);
    let area = frame.area();
    let preview_active = preview_has_control(view);
    let heading = if attention.reviewing() {
        "Request a revision"
    } else {
        match attention
            .focus
            .as_ref()
            .and_then(|item| item.owner.key.as_ref())
            .map(|key| browser.runtime_status(key))
        {
            Some(RuntimeStatus::Waiting { approval: true, .. }) => "Approval needed",
            Some(RuntimeStatus::Waiting { input: true, .. }) => "Input needed",
            _ => "Codex",
        }
    };

    if attention.in_queue() {
        let inner = crate::modal::shell(frame, "Attention mode", 56, 7);
        crate::modal::static_body(frame, inner, "Waiting for input or a result to review");
    } else if view.checkout_preview.has_dialog() {
        hits.block(area, Target::Barrier);
        view.checkout_preview.draw_attention_dialog(
            frame,
            &title,
            view.checkout_preview.attention_branch(browser),
            &|text| view.bindings.footer(browser, view, text),
        );
    } else if view
        .checkout_preview
        .shows_review(view.terminals.borrow().active)
    {
        hits.block(area, Target::Barrier);
        view.checkout_preview.draw_review(
            frame,
            &title,
            view.checkout_preview.attention_branch(browser),
        );
    } else if view.checkout_preview.preparing_review() {
        let inner = crate::modal::shell(frame, "Review", 52, 7);
        crate::modal::static_body(frame, inner, "Preparing preview…");
    } else {
        let name = super::ellipsize(
            title,
            area.width.saturating_sub(heading.len() as u16 + 4).into(),
        );
        let feedback = if preview_active {
            Some("Stopping preview…")
        } else {
            attention.notice()
        };
        let [header, status, terminal] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(u16::from(feedback.is_some())),
            Constraint::Min(0),
        ])
        .areas(Rect {
            height: area.height.saturating_sub(1),
            ..area
        });
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(heading, Style::default().fg(Color::Cyan)),
                Span::raw(format!("  {name}")),
            ])),
            header,
        );
        if let Some(feedback) = feedback {
            frame.render_widget(Paragraph::new(feedback), status);
        }
        let interactive = !preview_active && !view.modal_open();
        view.terminals
            .borrow_mut()
            .draw(frame, terminal, interactive, false);
        if interactive {
            hits.terminal(view);
        }
    }

    if area.height > 0 {
        let footer = Rect::new(area.x, area.bottom() - 1, area.width, 1);
        frame.render_widget(ratatui::widgets::Clear, footer);
        let mut left = footer;
        let actions = attention.reviewing() && !preview_active;
        let exit_key = view.bindings.hint("attention.queue", "Shift+F5 / Alt+`");
        let exit_label = format!(
            " {exit_key} {} ",
            if area.width >= 80 {
                "Exit Attention mode"
            } else {
                "Exit"
            }
        );
        let done_label = format!(
            " {} Done & next ",
            view.bindings.hint("attention.done", "F7")
        );
        let preview_label = format!(" {} Preview ", view.bindings.hint("preview.open", "F5"));
        for (label, control) in [
            (Some(exit_label), Control::Exit),
            (actions.then_some(done_label), Control::Done),
            (actions.then_some(preview_label), Control::Preview),
        ] {
            let Some(label) = label else { continue };
            let width = left.width.min(label.len() as u16);
            let hit = Rect::new(left.x, left.y, width, 1);
            hits.add(hit, Target::Attention(control));
            frame.render_widget(
                Paragraph::new(label).style(Style::default().fg(Color::Cyan)),
                hit,
            );
            left.x += width;
            left.width -= width;
        }
    }
}

pub(super) fn exit_shortcut(event: &Event, view: &mut View) -> bool {
    let Event::Key(key) = event else { return false };
    if !view.attention.enabled
        || !(super::drawer_shortcut(*key)
            || key.code == KeyCode::F(5) && key.modifiers == KeyModifiers::SHIFT)
    {
        return false;
    }
    if key.kind == KeyEventKind::Press {
        exit(view);
    }
    true
}

pub(super) fn click(control: Control, browser: &mut Browser, view: &mut View) {
    match control {
        Control::Exit => exit(view),
        Control::Done => {
            retire_review(&mut view.attention);
            advance(view);
        }
        Control::Preview => {
            if let Some(owner) = view.checkout_preview_owner(browser) {
                open_preview(view, owner);
            }
        }
    }
}

pub(super) fn focus_input(event: &Event, view: &mut View) -> bool {
    if !view.attention.enabled {
        return false;
    }
    let key = match event {
        Event::Key(key) if key.kind == KeyEventKind::Press => Some(*key),
        _ => None,
    };
    let pressed =
        |code| key.is_some_and(|key| key.code == code && key.modifiers == KeyModifiers::NONE);
    if view.attention.in_queue() && pressed(KeyCode::Esc) {
        exit(view);
        return true;
    }
    if holds_terminal(view) {
        return true;
    }
    if view.attention.reviewing() && !preview_has_control(view) && pressed(KeyCode::F(7)) {
        retire_review(&mut view.attention);
        advance(view);
        return true;
    }
    matches!(event, Event::Key(key)
        if super::attention_shortcut(*key)
            || key.modifiers == KeyModifiers::NONE && key.code == KeyCode::F(7))
}

fn focused_codex<'a>(
    browser: &'a Browser,
    terminals: &'a Manager,
) -> Option<(&'a SessionKey, &'a Session)> {
    let id = terminals.active?;
    codex_terminals(browser, terminals).find(|(_, terminal)| terminal.id == id)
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

pub(super) fn exit(view: &mut View) {
    advance(view);
    view.attention.enabled = false;
    view.attention.notice = None;
}

pub(super) fn open_preview(view: &mut View, owner: Owner) {
    if view.drawer_open {
        view.toggle_drawer();
    }
    view.focus = 1;
    view.git_focus = false;
    view.attention.enabled = true;
    view.attention.notice = None;
    let turn = latest_review(&view.attention.sessions, &owner);
    view.attention.focus = Some(FocusedItem {
        owner: owner.clone(),
        review: true,
        turn,
    });
    view.checkout_preview.prepare_review(owner);
}

pub(super) fn advance(view: &mut View) {
    if view.attention.reviewing() {
        view.checkout_preview.leave_review();
    }
    view.attention.cancel_handoff();
    view.attention.focus = None;
}

pub(super) fn complete_handoff(view: &mut View) {
    retire_review(&mut view.attention);
    if let Some(handoff) = &view.attention.handoff
        && let Some(session) = view.attention.sessions.get_mut(&handoff.key)
        && matches!(session.status, RuntimeStatus::Waiting { .. })
    {
        // Let a slower status source catch up with the one that saw work start.
        session.waiting_refresh_until = Some(Instant::now() + WAITING_REFRESH_GRACE);
    }
    advance(view);
}

fn retire_review(attention: &mut Attention) {
    if let Some(item) = &attention.focus
        && let Some(turn) = &item.turn
        && let Some(key) = &item.owner.key
    {
        attention.reviewed.insert(key.clone(), turn.clone());
    }
}

pub(super) fn focus_next(browser: &mut Browser, view: &mut View) -> bool {
    let (targets, _) = targets(browser, view, true);
    for (priority, _, key, id) in targets {
        let turn = (priority == Priority::Review)
            .then(|| view.attention.sessions.get(&key)?.latest.clone())
            .flatten();
        open_session_terminal(browser, view, id);
        if let Some(owner) = view.checkout_preview_owner(browser)
            && owner.id == id
            && owner.key.as_ref() == Some(&key)
        {
            if turn.is_some() {
                view.checkout_preview.prepare_review(owner.clone());
            }
            view.attention.focus = Some(FocusedItem {
                owner,
                review: priority == Priority::Review,
                turn,
            });
            return true;
        }
        view.terminals.borrow_mut().input_error.take();
    }
    false
}

type Target = (Priority, Instant, SessionKey, u64);

fn targets(browser: &Browser, view: &View, focus: bool) -> (Vec<Target>, bool) {
    let (targets, checking) = {
        let terminals = view.terminals.borrow();
        let current = terminals
            .open_terminals()
            .find(|terminal| Some(terminal.id) == terminals.active)
            .and_then(|terminal| terminals.context_key(terminal, browser));
        let mut targets = Vec::new();
        let mut checking = false;
        for (key, terminal) in eligible_terminals(browser, &terminals) {
            if (!focus && (Some(terminal.id) == terminals.active || Some(key) == current))
                || !available_worktree(browser, &terminal.folder)
            {
                continue;
            }
            let status = browser.runtime_status(key);
            if let Some(session) = view.attention.sessions.get(key) {
                if session.status != status {
                    continue;
                }
                if let Some((priority, since)) = session.rank()
                    && !(focus
                        && priority == Priority::Waiting
                        && session
                            .waiting_refresh_until
                            .is_some_and(|until| Instant::now() < until))
                    && !(focus
                        && priority == Priority::Review
                        && view.attention.reviewed.get(key) == session.latest.as_ref())
                {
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
    (targets, checking)
}

pub(super) fn next(browser: &mut Browser, view: &mut View) {
    if view.attention.enabled {
        return;
    }
    let (targets, checking) = targets(browser, view, false);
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
    use crossterm::event::KeyEvent;

    #[test]
    fn exit_shortcuts_only_act_on_a_press_in_attention_mode() {
        for (code, modifiers) in [
            (KeyCode::F(5), KeyModifiers::SHIFT),
            (KeyCode::Char('`'), KeyModifiers::ALT),
        ] {
            let mut view = View::default();
            view.attention.enabled = true;
            for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
                let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
                assert!(exit_shortcut(&event, &mut view));
                assert!(view.attention.enabled);
            }
            let press = Event::Key(KeyEvent::new(code, modifiers));
            assert!(exit_shortcut(&press, &mut view));
            assert!(!view.attention.enabled);
            assert!(!view.drawer_open);
            assert!(!exit_shortcut(&press, &mut view));
        }
    }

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
                source: 3,
                submitted,
                terminal_after: Some(100),
                legacy_terminal_was_resting: false,
                shared_was_resting: false,
                standalone_was_resting: false,
                confirmed: None,
            }),
            ..Attention::default()
        };
        let shared =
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
        let standalone = |poll_started, key, status| Update::StandaloneLive {
            generation: 2,
            source: 3,
            poll_started,
            threads: BTreeMap::from([(key, (status, None))]),
            waiting: BTreeMap::new(),
        };
        let running = Some(RuntimeStatus::Running);
        let fresh = submitted + Duration::from_millis(1);
        attention.observe_live(2, &shared(2, 3, submitted, running, None));
        attention.observe_live(2, &shared(1, 3, fresh, running, None));
        attention.observe_live(2, &shared(2, 4, fresh, running, None));
        attention.observe_live(2, &shared(2, 3, fresh, None, Some("offline".into())));
        attention.observe_live(2, &shared(2, 3, fresh, running, None));
        let handoff = attention.handoff.as_ref().unwrap();
        assert!(handoff.confirmed.is_none());
        assert!(!handoff.hosted_started(running, Some(99)));
        assert!(!handoff.hosted_started(running, None));
        assert!(handoff.hosted_started(Some(RuntimeStatus::Idle), Some(101)));

        attention.observe_live(2, &standalone(fresh, key.clone(), RuntimeStatus::Running));
        assert!(attention.handoff.as_ref().unwrap().confirmed.is_none());
        attention.observe_live(2, &standalone(fresh, key.clone(), RuntimeStatus::Idle));
        let mut other = key.clone();
        other.native_id = "other".into();
        attention.observe_live(2, &standalone(fresh, other, RuntimeStatus::Running));
        attention.observe_live(
            2,
            &standalone(submitted, key.clone(), RuntimeStatus::Running),
        );
        assert!(attention.handoff.as_ref().unwrap().confirmed.is_none());
        attention.observe_live(2, &standalone(fresh, key.clone(), RuntimeStatus::Running));
        assert_eq!(attention.handoff.as_ref().unwrap().confirmed, Some(fresh));

        // A later resting snapshot doesn't erase evidence of a short turn.
        attention.observe_live(2, &shared(2, 3, fresh, Some(RuntimeStatus::Idle), None));
        assert_eq!(attention.handoff.as_ref().unwrap().confirmed, Some(fresh));
        let later = fresh + Duration::from_millis(1);
        attention.observe_live(2, &shared(2, 3, later, running, None));
        assert_eq!(attention.handoff.as_ref().unwrap().confirmed, Some(later));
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
                                subagent: None,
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
