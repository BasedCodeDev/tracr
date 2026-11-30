use super::{View, session_navigation};
use crate::{
    attention_queue::AttentionItem,
    browser::Browser,
    checkout_preview::{Owner, ReviewTransfer},
    domain::{RuntimeStatus, SessionKey},
    inline_terminal::{Manager, Session, monotonic_ns},
    providers::codex::{LatestTurn, TurnState, latest_turn},
    terminal_host::{
        AttentionDestination, AttentionObservation, MAX_ATTENTION_EXCLUSIONS,
        attention::FLAG_WAITING_PREFIX,
    },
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
    time::{Duration, Instant},
};

use tokio::task::JoinHandle;

pub(super) const ENABLED_LABEL: &str = "Attention mode on";

#[derive(Default)]
pub struct Attention {
    sessions: BTreeMap<SessionKey, SessionAttention>,
    notice: Option<(Instant, &'static str)>,
    pub(super) enabled: bool,
    focus: Option<FocusedItem>,
    published: Option<Publication>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control {
    Exit,
    Done,
    Preview,
    Actions,
}

struct FocusedItem {
    owner: Owner,
    review: bool,
    turn: Option<String>,
}

#[derive(PartialEq, Eq)]
struct Publication {
    terminal: u64,
    control: u64,
    key: SessionKey,
    observation: Option<AttentionObservation>,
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
    waiting_since_ns: Option<u64>,
    latest: Option<String>,
    ready: bool,
    ready_since_ns: Option<u64>,
    hosted_started_at: Option<u64>,
    revised: bool,
    lookup: Lookup,
    can_retry: bool,
}

impl SessionAttention {
    fn new() -> Self {
        Self {
            status: RuntimeStatus::Unknown,
            waiting_since_ns: None,
            latest: None,
            ready: false,
            ready_since_ns: None,
            hosted_started_at: None,
            revised: false,
            lookup: Lookup::Settled,
            can_retry: false,
        }
    }

    fn observe(&mut self, status: RuntimeStatus, now: Instant) {
        if self.status == status {
            return;
        }
        if matches!(status, RuntimeStatus::Waiting { .. }) && self.waiting_since_ns.is_none() {
            self.waiting_since_ns = monotonic_ns();
        } else if matches!(status, RuntimeStatus::Running | RuntimeStatus::Idle) {
            self.waiting_since_ns = None;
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
                self.ready = false;
                self.ready_since_ns = None;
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
                    if changed || !self.ready {
                        self.ready_since_ns = monotonic_ns();
                    }
                    self.ready = true;
                    self.revised = false;
                } else {
                    self.ready = false;
                    self.ready_since_ns = None;
                }
                self.latest = Some(turn.id);
                completed && self.revised
            }
            _ => {
                self.ready = false;
                self.ready_since_ns = None;
                true
            }
        };
        if retry && self.can_retry {
            // Idle can arrive before the updated turn history.
            self.can_retry = false;
            self.lookup = Lookup::Queued(now + Duration::from_secs(1));
        }
    }

    fn completed(&self) -> Option<&str> {
        (self.status == RuntimeStatus::Idle && matches!(self.lookup, Lookup::Settled) && self.ready)
            .then_some(self.latest.as_deref())
            .flatten()
    }

    fn observation(
        &self,
        browser: &Browser,
        key: &SessionKey,
        terminal: &Session,
    ) -> Option<AttentionObservation> {
        let (item, first_observed_ns, hosted_waiting_sequence) = match self.status {
            RuntimeStatus::Waiting { .. } => {
                if let Some(waiting) = terminal.codex_waiting
                    && matches!(terminal.codex_activity, Some(RuntimeStatus::Waiting { .. }))
                {
                    (
                        AttentionItem::Waiting(format!(
                            "hosted:{}:{}",
                            terminal.id, waiting.sequence
                        )),
                        waiting.first_observed_ns,
                        Some(waiting.sequence),
                    )
                } else if let Some(waiting) = browser.standalone_waiting(key) {
                    (
                        AttentionItem::Waiting(format!("native:{}", waiting.call_id)),
                        waiting.first_observed_ns,
                        None,
                    )
                } else {
                    (
                        AttentionItem::Waiting(format!(
                            "{FLAG_WAITING_PREFIX}{}:{}",
                            terminal.id,
                            self.waiting_since_ns.unwrap_or_default(),
                        )),
                        self.waiting_since_ns,
                        None,
                    )
                }
            }
            RuntimeStatus::Idle => (
                AttentionItem::Completed(self.completed()?.into()),
                self.ready_since_ns,
                None,
            ),
            _ => return None,
        };
        Some(AttentionObservation {
            item,
            first_observed_ns,
            hosted_waiting_sequence,
        })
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
    pub(super) fn reviewing(&self) -> bool {
        self.enabled && self.focus.as_ref().is_some_and(|item| item.review)
    }

    pub(super) async fn update(&mut self, browser: &Browser, terminals: &Manager) {
        let now = Instant::now();
        let observed = terminals
            .open_terminals()
            .find(|terminal| Some(terminal.id) == terminals.active && !terminal.is_closing())
            .and_then(|terminal| {
                let key = terminals.context_key(terminal, browser)?;
                (key.provider.0 == "codex"
                    && !browser
                        .session_record(key)
                        .is_some_and(|session| session.archived))
                .then_some((key, terminal))
            });
        let Some((key, terminal)) = observed else {
            self.sessions.clear();
            return;
        };
        self.sessions.retain(|previous, _| previous == key);
        let session = self
            .sessions
            .entry(key.clone())
            .or_insert_with(SessionAttention::new);
        let status = terminal
            .codex_activity
            .filter(|status| {
                matches!(status, RuntimeStatus::Waiting { .. }) && terminal.codex_waiting.is_some()
            })
            .unwrap_or_else(|| browser.runtime_status(key));

        // A fast turn can start and finish between two UI polls.
        if terminal.codex_started_at > session.hosted_started_at {
            if session.status == RuntimeStatus::Idle {
                session.observe(RuntimeStatus::Running, now);
            }
            session.hosted_started_at = terminal.codex_started_at;
        }
        session.observe(status, now);

        if let Lookup::Checking(task) = &mut session.lookup
            && task.is_finished()
        {
            let turn = task.await.ok().flatten();
            session.checked(turn, now);
        }
        if !matches!(session.lookup, Lookup::Queued(after) if after <= now) {
            return;
        }
        let source = browser
            .specs
            .iter()
            .find(|spec| spec.creation_source_id() == Some(&key.source_id));
        if let Some(crate::browser::SourceSpec::Codex { binary, source }) = source {
            let (binary, source, thread) = (binary.clone(), source.clone(), key.native_id.clone());
            session.lookup = Lookup::Checking(tokio::spawn(async move {
                latest_turn(&binary, &source, &thread).await
            }));
        } else {
            session.lookup = Lookup::Settled;
            session.ready = false;
            session.ready_since_ns = None;
        }
    }

    pub(super) fn publish(
        &mut self,
        browser: &Browser,
        terminals: &Manager,
        displayed: Option<u64>,
    ) {
        let Some((terminal, key, control)) = terminals
            .open_terminals()
            .find(|terminal| Some(terminal.id) == displayed && !terminal.is_closing())
            .and_then(|terminal| {
                let key = terminals.conversation_key(terminal)?;
                Some((
                    terminal,
                    key,
                    terminals.attention_control(terminal.id, key)?,
                ))
            })
        else {
            self.published = None;
            return;
        };
        let publication = Publication {
            terminal: terminal.id,
            control,
            key: key.clone(),
            observation: self
                .sessions
                .get(key)
                .and_then(|state| state.observation(browser, key, terminal)),
        };
        if self.published.as_ref() != Some(&publication)
            && terminals
                .publish_attention(publication.terminal, key, publication.observation.clone())
                .unwrap_or(false)
        {
            self.published = Some(publication);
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
    if let Some(item) = &view.attention.focus
        && !view
            .checkout_preview_owner(browser)
            .is_some_and(|owner| owner == item.owner && owner.folder.is_dir())
    {
        exit(view);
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
    sessions
        .get(owner.key.as_ref()?)?
        .completed()
        .map(String::from)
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
    view.checkout_preview.preparing_review()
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

pub(super) fn transfer_review(view: &View, terminal: Option<u64>) -> Option<ReviewTransfer> {
    let item = view.attention.focus.as_ref()?;
    if displayed_review(view) != terminal || terminal != Some(item.owner.id) {
        return None;
    }
    view.checkout_preview
        .transfer(&item.owner, item.turn.clone())
}

pub(super) fn detach_review(view: &mut View) {
    if let Some(item) = view.attention.focus.take() {
        view.checkout_preview.detach_review(&item.owner);
    }
    view.attention.enabled = false;
    view.attention.notice = None;
}

pub(super) fn restore_review(browser: &Browser, view: &mut View, transfer: ReviewTransfer) {
    let Some(owner) = view
        .checkout_preview_owner(browser)
        .filter(|owner| owner.id == transfer.terminal && owner.key.as_ref() == Some(&transfer.key))
    else {
        return;
    };
    let Some(channel) = view.terminals.borrow().checkout_preview_channel(&owner) else {
        return;
    };
    view.attention.enabled = true;
    view.attention.focus = Some(FocusedItem {
        owner: owner.clone(),
        review: true,
        turn: transfer.turn.clone(),
    });
    let status = super::preview_runtime(browser, &owner);
    view.checkout_preview
        .restore_review(owner, transfer, channel, status);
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
    let heading = "Request a revision";

    if view.checkout_preview.has_dialog() {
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
            (Some(" Actions ".into()), Control::Actions),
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
        Control::Done => done(browser, view),
        Control::Actions => super::open_help(browser, view),
        Control::Preview => {
            if let Some(owner) = view.checkout_preview_owner(browser) {
                open_preview(view, owner);
            }
        }
    }
}

pub(super) fn focus_input(event: &Event, browser: &Browser, view: &mut View) -> bool {
    if !view.attention.enabled {
        return false;
    }
    let key = match event {
        Event::Key(key) if key.kind == KeyEventKind::Press => Some(*key),
        _ => None,
    };
    let pressed =
        |code| key.is_some_and(|key| key.code == code && key.modifiers == KeyModifiers::NONE);
    if holds_terminal(view) {
        return true;
    }
    if view.attention.reviewing() && !preview_has_control(view) && pressed(KeyCode::F(7)) {
        done(browser, view);
        return true;
    }
    matches!(event, Event::Key(key)
        if key.modifiers == KeyModifiers::NONE && key.code == KeyCode::F(7))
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
    let turn = view
        .attention
        .focus
        .as_ref()
        .filter(|item| item.owner == owner)
        .and_then(|item| item.turn.clone())
        .or_else(|| latest_review(&view.attention.sessions, &owner));
    view.attention.focus = Some(FocusedItem {
        owner: owner.clone(),
        review: true,
        turn,
    });
    prepare_checkout_review(view, owner);
}

fn prepare_checkout_review(view: &mut View, owner: Owner) {
    let channel = view.terminals.borrow().checkout_preview_channel(&owner);
    view.checkout_preview
        .bind_review_channel(owner.clone(), channel);
    view.checkout_preview.prepare_review(owner);
}

pub(super) fn advance(view: &mut View) {
    if view.attention.reviewing() {
        view.checkout_preview.leave_review();
    }
    view.attention.focus = None;
}

fn done(browser: &Browser, view: &mut View) {
    let displayed = session_navigation::manager_display(view);
    {
        let terminals = view.terminals.borrow();
        // A completed lookup may have settled since the last publication.
        view.attention.publish(browser, &terminals, displayed);
        if let Some(item) = &view.attention.focus
            && let Some(turn) = &item.turn
            && let Some(key) = &item.owner.key
        {
            let _ = terminals.acknowledge_attention(item.owner.id, key, turn);
        }
    }
    exit(view);
    next(browser, view);
}

pub(super) fn next(browser: &Browser, view: &mut View) {
    next_with_focus(browser, view, |terminals, selection| {
        session_navigation::focus_session_destination(terminals, &selection.destination, || {
            terminals.revalidate_attention(selection).unwrap_or(false)
        })
        .is_ok()
    });
}

fn next_with_focus(
    browser: &Browser,
    view: &mut View,
    mut focus: impl FnMut(&Manager, &AttentionDestination) -> bool,
) {
    let displayed = session_navigation::manager_display(view);
    let terminals = view.terminals.borrow();
    view.attention.publish(browser, &terminals, displayed);
    let mut excluded = Vec::new();
    while excluded.len() < MAX_ATTENTION_EXCLUSIONS {
        let Ok(Some(selection)) = terminals.select_attention(&excluded) else {
            break;
        };
        let focused = focus(&terminals, &selection);
        let _ = terminals.finish_attention(&selection, focused);
        // Focus may already have moved if the destination changed during dispatch.
        if focused {
            view.attention.notice = None;
            return;
        }
        excluded.push(selection.target);
    }
    view.attention.notice = Some((
        Instant::now() + Duration::from_secs(2),
        "No reachable sessions need attention",
    ));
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
    fn shared_route_visits_three_controllers_and_keeps_exact_review_across_swap() {
        use crate::{
            browser::{NativeWaiting, SourceSpec, Update},
            config::SourceConfig,
            domain::{LaunchCommand, ProviderId, SourceId},
            session_focus::REGISTRATION_VERSION,
            terminal_host::{
                DestinationLookup, PlatformRegistration, tests::with_test_connections,
            },
        };

        const WAITING: RuntimeStatus = RuntimeStatus::Waiting {
            approval: false,
            input: true,
        };
        const REQUEST_SCRIPT: &str = r#"import os, tty
tty.setraw(0)
waiting = b'\x1b]7501;state=blocked:app=codex:kind=permission\x07'
os.write(1, waiting)
os.read(0, 1)
os.write(1, b'\x1b]7501;state=working:app=codex\x07' + waiting)
os.read(0, 1)
"#;

        let fixture = tempfile::tempdir().unwrap();
        let source_id = SourceId("fixture".into());
        let key = |id: &str| SessionKey {
            provider: ProviderId("codex".into()),
            source_id: source_id.clone(),
            native_id: id.into(),
        };
        let (ka, kb, kc) = (key("a"), key("b"), key("c"));
        let mut browser = Browser::new(vec![SourceSpec::Codex {
            binary: "/bin/false".into(),
            source: SourceConfig {
                id: source_id,
                home: fixture.path().into(),
            },
        }]);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let native = |browser: &mut Browser, call: &str| {
            browser.apply(Update::StandaloneLive {
                generation: browser.generation,
                source: 0,
                poll_started: Instant::now(),
                threads: BTreeMap::from([(kc.clone(), (WAITING, None))]),
                waiting: BTreeMap::from([(
                    kc.clone(),
                    NativeWaiting {
                        call_id: call.into(),
                        first_observed_ns: monotonic_ns(),
                    },
                )]),
            });
        };
        let open = |mut manager: Manager, key: &SessionKey, command, args: Vec<String>| {
            manager.register_view(Some(PlatformRegistration {
                version: REGISTRATION_VERSION,
                payload: r#"{"version":1,"window":{"instance":"fixture","stable_id":"abc"},"pane":null}"#.into(),
            })).unwrap();
            manager
                .launch(
                    &LaunchCommand {
                        executable: command,
                        cwd: fixture.path().to_owned(),
                        args: args.into_iter().map(Into::into).collect(),
                        env: vec![],
                    },
                    Some(key.clone()),
                    key.native_id.clone(),
                )
                .unwrap();
            manager.visible = true;
            let id = manager.active.unwrap();
            manager.publish_display(Some(id)).unwrap();
            let mut view = View::default();
            *view.terminals.get_mut() = manager;
            (view, id)
        };
        let update = |view: &mut View, browser: &Browser| {
            let displayed = session_navigation::manager_display(view);
            runtime.block_on(view.attention.update(browser, view.terminals.get_mut()));
            view.attention
                .publish(browser, view.terminals.get_mut(), displayed);
        };
        let wait_for_sequence = |view: &mut View, id: u64, sequence| {
            let manager = view.terminals.get_mut();
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                manager.wake_display_poll();
                manager.poll();
                if manager.open_terminals().any(|terminal| {
                    terminal.id == id
                        && terminal
                            .codex_waiting
                            .is_some_and(|event| event.sequence == sequence)
                }) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "PTY waiting report did not arrive"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        with_test_connections(|[(ma, _), (mb, _), (mc, _)]| {
            // No paths are linked Git worktrees.
            let (mut a, ta) = open(ma, &ka, "/bin/sleep".into(), vec!["60".into()]);
            let (mut b, tb) = open(
                mb,
                &kb,
                "/usr/bin/python3".into(),
                vec!["-c".into(), REQUEST_SCRIPT.into()],
            );
            let (mut c, tc) = open(mc, &kc, "/bin/sleep".into(), vec!["60".into()]);
            let complete =
                |view: &mut View, browser: &Browser, key: &SessionKey, id: u64, turn_id: &str| {
                    let mut state = SessionAttention::new();
                    state.observe(RuntimeStatus::Idle, Instant::now());
                    state.checked(turn(turn_id, TurnState::Completed), Instant::now());
                    view.attention.sessions.insert(key.clone(), state);
                    view.attention
                        .publish(browser, view.terminals.get_mut(), Some(id));
                };
            complete(&mut a, &browser, &ka, ta, "reviewed");
            wait_for_sequence(&mut b, tb, 1);
            update(&mut b, &browser);
            native(&mut browser, "first-input");
            update(&mut c, &browser);

            let mut attempted = Vec::new();
            next_with_focus(&browser, &mut a, |manager, selection| {
                assert!(manager.revalidate_attention(selection).unwrap());
                attempted.push(selection.destination.terminal);
                // The older approval cannot be focused. Try the input request.
                selection.destination.terminal == tc
            });
            assert_eq!(attempted, [tb, tc]);
            assert!(a.attention.notice().is_none());
            for (view, id) in [(&a, ta), (&b, tb), (&c, tc)] {
                assert_eq!(view.terminals.borrow().active, Some(id));
            }
            assert!(!c.attention.enabled);

            let route = |from: &mut View, browser: &Browser, target| {
                let mut focused = Vec::new();
                next_with_focus(browser, from, |manager, selection| {
                    assert!(manager.revalidate_attention(selection).unwrap());
                    focused.push(selection.destination.terminal);
                    true
                });
                assert_eq!(focused, [target]);
            };
            route(&mut c, &browser, tb);
            route(&mut b, &browser, ta);

            native(&mut browser, "replacement-input");
            update(&mut c, &browser);
            let replacement = b.terminals.borrow().select_attention(&[]).unwrap().unwrap();
            assert_eq!(
                replacement.target.item,
                AttentionItem::Waiting("native:replacement-input".into())
            );

            // Working plus the next same-kind request can arrive in a single PTY chunk.
            let stale = a
                .terminals
                .borrow()
                .select_attention(&[replacement.target])
                .unwrap()
                .unwrap();
            assert_eq!(stale.destination.terminal, tb);
            b.terminals
                .get_mut()
                .input(&Event::Key(KeyCode::Char('x').into()))
                .unwrap();
            wait_for_sequence(&mut b, tb, 2);
            assert!(!a.terminals.borrow().revalidate_attention(&stale).unwrap());
            update(&mut b, &browser);
            complete(&mut c, &browser, &kc, tc, "unvisited");
            route(&mut a, &browser, tb);

            a.attention.enabled = true;
            a.attention.focus = Some(FocusedItem {
                owner: Owner {
                    id: ta,
                    key: Some(ka.clone()),
                    folder: fixture.path().into(),
                },
                review: true,
                turn: Some("reviewed".into()),
            });
            done(&browser, &mut a);
            assert!(!a.attention.enabled);

            let DestinationLookup::Elsewhere(destination) =
                c.terminals.get_mut().destination(ta).unwrap()
            else {
                panic!("the completed session is still displayed across views");
            };
            let source = c.terminals.get_mut().swap_source(Some(tc)).unwrap();
            c.terminals.get_mut().swap(source, destination).unwrap();
            for (view, id) in [(&mut a, tc), (&mut c, ta)] {
                let manager = view.terminals.get_mut();
                manager.wake_display_poll();
                manager.poll();
                assert!(manager.take_swap().is_some());
                assert_eq!(manager.active, Some(id));
                manager.publish_display(Some(id)).unwrap();
            }
            complete(&mut c, &browser, &ka, ta, "reviewed");
            assert_eq!(
                b.terminals
                    .borrow()
                    .select_attention(&[])
                    .unwrap()
                    .unwrap()
                    .target
                    .session,
                kc
            );
            a.terminals.get_mut().publish_display(None).unwrap();
            assert!(
                b.terminals
                    .borrow()
                    .select_attention(&[])
                    .unwrap()
                    .is_none()
            );
            complete(&mut c, &browser, &ka, ta, "later");
            route(&mut b, &browser, ta);
        });
    }

    fn turn(id: &str, state: TurnState) -> Option<LatestTurn> {
        Some(LatestTurn {
            id: id.into(),
            state,
        })
    }

    #[test]
    fn revisions_need_a_different_completed_latest_turn() {
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        let mut session = SessionAttention::new();
        session.observe(RuntimeStatus::Idle, start);
        session.checked(turn("first", TurnState::Completed), start);
        assert_eq!(session.completed(), Some("first"));

        session.observe(RuntimeStatus::Unknown, later);
        assert!(session.completed().is_none());
        session.observe(RuntimeStatus::Idle, later);
        assert!(session.completed().is_none());
        session.checked(turn("first", TurnState::Completed), later);
        assert_eq!(session.completed(), Some("first"));

        session.observe(RuntimeStatus::Running, later);
        session.observe(RuntimeStatus::Idle, later);
        session.checked(turn("first", TurnState::Completed), later);
        assert!(session.completed().is_none());
        assert!(matches!(session.lookup, Lookup::Queued(_)));
        session.checked(turn("second", TurnState::InProgress), later);
        assert!(session.completed().is_none());
        session.checked(turn("second", TurnState::Completed), later);
        assert_eq!(session.completed(), Some("second"));

        session.observe(RuntimeStatus::Running, later);
        session.observe(RuntimeStatus::Idle, later);
        session.checked(turn("interrupted", TurnState::Other), later);
        assert!(session.completed().is_none());
    }

    #[tokio::test]
    async fn leaving_idle_cancels_inflight_history_and_failed_checks_stop_retrying() {
        let now = Instant::now();
        let mut session = SessionAttention::new();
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
        assert!(session.completed().is_none());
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
        let mut session = SessionAttention::new();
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
}
