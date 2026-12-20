use super::*;
use crate::inline_terminal::titles::Thread;
use crate::providers::codex_standalone::{self, GroupWriters, move_client};
use codex_release::{StopSelection, daemon_restart};
use std::collections::{BTreeMap, BTreeSet};
use tokio::sync::watch;

pub(super) type TerminalSnapshot = Vec<(SessionKey, Vec<DiscardTerminal>, Vec<Thread>)>;

pub(super) struct StopTerminals {
    pub snapshot: watch::Receiver<TerminalSnapshot>,
    pub host_pid: Option<u32>,
}

impl StopTerminals {
    fn borrow(&self) -> watch::Ref<'_, TerminalSnapshot> {
        self.snapshot.borrow()
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Member {
    session: SessionSummary,
    attached_to: Option<String>,
    turn: Option<ActiveTurn>,
    commands: Vec<Terminal>,
    loaded: bool,
    writer: Option<codex_standalone::Process>,
    agent: bool,
    blocker: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct StopPlan {
    clients: BTreeMap<u32, move_client::Client>,
    restart: Option<daemon_restart::Review>,
    members: Vec<Member>,
    terminals: BTreeMap<SessionKey, Vec<DiscardTerminal>>,
    groups: BTreeMap<u64, GroupWriters>,
    snapshot: TerminalSnapshot,
    terminal_sessions: BTreeMap<SessionKey, BTreeSet<SessionKey>>,
}

impl StopPlan {
    fn needs_review(&self) -> bool {
        self.clients
            .values()
            .any(move_client::Client::requires_review)
            || self.members.iter().filter(|m| !m.agent).count() > 1
    }

    pub(super) fn label(&self) -> String {
        if self.restart.is_some() {
            return "Restart shared daemon".into();
        }
        match self.members.len() {
            1 => "Stop".into(),
            2 => "Stop both chats".into(),
            n => format!("Stop all {n} chats"),
        }
    }

    pub(super) fn description(&self) -> String {
        if let Some(review) = &self.restart {
            let mut body = format!(
                "The shared Codex daemon (PID {}) retained a writer after Stop. Restarting it can disconnect every listed session and interrupt their work. Saved history remains available.\n",
                review.daemon.pid
            );
            for (id, item) in &review.sessions {
                let _ = writeln!(
                    body,
                    "\n{} · {}{}",
                    safe_text(&item.session.title),
                    safe_text(id),
                    if item.guardian { " (guardian)" } else { "" }
                );
                if let Some(turn) = &item.turn {
                    let _ = writeln!(
                        body,
                        "  {} · turn {}",
                        turn.status.label().unwrap_or("Active"),
                        safe_text(&turn.id)
                    );
                }
                for cmd in &item.commands {
                    let _ = writeln!(
                        body,
                        "  Command {} · {}",
                        safe_text(&cmd.process_id),
                        safe_text(&cmd.command)
                    );
                }
            }
            return body;
        }
        let mut body = String::from(
            "Review the chats and work that will stop together. Saved conversations remain available.\n",
        );
        for client in self.clients.values() {
            body.push_str(&client.summary());
        }
        for member in &self.members {
            let _ = write!(body, "\n{}\n", safe_text(&member.session.title));
            if let Some(turn) = &member.turn {
                let _ = writeln!(
                    body,
                    "  {} · turn {}",
                    turn.status.label().unwrap_or("Active"),
                    safe_text(&turn.id)
                );
            }
            for command in &member.commands {
                let _ = writeln!(body, "  Command: {}", safe_text(&command.command));
            }
        }
        body
    }
}

pub(crate) enum SingleOutcome {
    Stopped(Vec<SessionKey>),
    Partial {
        released: Vec<SessionKey>,
        still_loaded: usize,
        detail: String,
    },
    Review(PathBuf, Box<SessionTarget>, StopPlan),
}

type Inventory = Vec<(SessionSummary, Option<String>)>;

#[derive(Debug)]
struct Impact {
    hosted: BTreeMap<SessionKey, BTreeSet<SessionKey>>,
    affected: BTreeSet<SessionKey>,
    agents: BTreeSet<SessionKey>,
    closing: BTreeMap<SessionKey, Vec<DiscardTerminal>>,
}

fn impact_with_writers(
    selected: &SessionSummary,
    loaded: &Inventory,
    terminals: &TerminalSnapshot,
    direct: &BTreeMap<u64, BTreeSet<SessionKey>>,
    external: &BTreeSet<SessionKey>,
) -> Result<Impact, String> {
    // A PTY can display several attached chats. Resolve abbreviated titles only when unique
    // among loaded conversations from that source. A separately hosted chat keeps its client.
    let mut affected = external.clone();
    affected.insert(selected.key.clone());
    let mut agents = BTreeSet::new();
    let mut hosted = BTreeMap::<SessionKey, BTreeSet<SessionKey>>::new();
    let mut closing = BTreeMap::<SessionKey, Vec<DiscardTerminal>>::new();
    let mut associations = Vec::new();
    for (current, handles, history) in terminals {
        if current.source_id != selected.key.source_id {
            continue;
        }
        let mut observed = BTreeSet::from([current.clone()]);
        observed.extend(handles.iter().filter_map(|handle| handle.key.clone()));
        for title in history {
            let mut matches = loaded
                .iter()
                .filter(|(session, _)| title.matches_key(&session.key));
            if let Some((session, _)) = matches.next()
                && matches.next().is_none()
            {
                observed.insert(session.key.clone());
            }
        }
        associations.push((current, handles, observed));
    }
    loop {
        let previous = affected.len();
        for (session, _) in loaded {
            if session
                .parent_key()
                .is_some_and(|key| affected.contains(&key))
                && affected.insert(session.key.clone())
            {
                agents.insert(session.key.clone());
            }
        }
        for (current, handles, observed) in &associations {
            let independently_hosted = |key: &SessionKey| {
                key != *current && associations.iter().any(|(other, _, _)| *other == key)
            };
            // Only include historical identities connected by live attachment edges.
            let mut sharing = BTreeSet::from([(*current).clone()]);
            for sessions in handles.iter().filter_map(|h| direct.get(&h.id)) {
                sharing.extend(sessions.iter().cloned());
            }
            loop {
                let size = sharing.len();
                for (session, parent) in loaded {
                    let Some(parent) = parent else { continue };
                    let parent = SessionKey {
                        native_id: parent.clone(),
                        ..session.key.clone()
                    };
                    if independently_hosted(&session.key) || independently_hosted(&parent) {
                        continue;
                    }
                    if observed.contains(&session.key)
                        && observed.contains(&parent)
                        && (sharing.contains(&session.key) || sharing.contains(&parent))
                    {
                        sharing.insert(session.key.clone());
                        sharing.insert(parent);
                    }
                }
                if sharing.len() == size {
                    break;
                }
            }
            if !sharing.is_disjoint(&affected) {
                if handles.iter().any(|handle| !handle.owned) {
                    return Err("Tracr could not verify control of this terminal.".into());
                }
                closing.entry((*current).clone()).or_default();
                affected.extend(sharing.iter().cloned());
                hosted
                    .entry((*current).clone())
                    .or_default()
                    .extend(sharing.iter().cloned());
                for (session, parent) in loaded {
                    if parent
                        .as_ref()
                        .is_some_and(|id| sharing.iter().any(|key| &key.native_id == id))
                        && !sharing.contains(&session.key)
                        && !independently_hosted(&session.key)
                    {
                        return Err(format!(
                            "Could not verify which terminal owns {}. Chats remain open.",
                            safe_text(&session.title)
                        ));
                    }
                }
            }
        }
        if affected.len() == previous {
            break;
        }
    }
    for (current, handles, _) in associations {
        if let Some(list) = closing.get_mut(current) {
            list.extend(handles.iter().cloned());
        }
    }
    for list in closing.values_mut() {
        list.sort_by_key(|handle| handle.id);
    }
    Ok(Impact {
        affected,
        agents,
        closing,
        hosted,
    })
}

#[cfg(test)]
fn impact(
    selected: &SessionSummary,
    loaded: &Inventory,
    terminals: &TerminalSnapshot,
) -> Result<Impact, String> {
    impact_with_writers(
        selected,
        loaded,
        terminals,
        &BTreeMap::new(),
        &BTreeSet::new(),
    )
}

pub(super) struct Reporter {
    root: SessionSummary,
    sender: mpsc::UnboundedSender<StopUpdate>,
    current: Option<SessionSummary>,
    pending: BTreeMap<SessionKey, SessionSummary>,
}

impl Reporter {
    pub(super) fn new(root: SessionSummary, sender: mpsc::UnboundedSender<StopUpdate>) -> Self {
        Self {
            root,
            sender,
            current: None,
            pending: BTreeMap::new(),
        }
    }

    fn step(&mut self, session: &SessionSummary, step: String) {
        self.current = Some(session.clone());
        let _ = self
            .sender
            .send((session.clone(), StopStatus::Progress(step)));
        if session.key != self.root.key {
            let summary = format!("Stopping {}…", safe_text(&session.title));
            let _ = self
                .sender
                .send((self.root.clone(), StopStatus::Progress(summary)));
        }
    }

    fn stopped(&mut self, session: &SessionSummary) {
        self.current = None;
        self.pending.remove(&session.key);
        let _ = self.sender.send((session.clone(), StopStatus::Stopped));
    }

    pub(super) fn incomplete(&mut self, reason: &str) {
        if let Some(session) = self.current.take() {
            self.pending.insert(session.key.clone(), session);
        }
        for session in std::mem::take(&mut self.pending).into_values() {
            let _ = self.sender.send((
                session,
                StopStatus::Failed(format!(
                    "Unverified · {} Review the session again.",
                    safe_text(reason)
                )),
            ));
        }
    }

    pub(super) fn fail(&self, reason: &str) {
        if let Some(member) = &self.current {
            let _ = self
                .sender
                .send((member.clone(), StopStatus::Failed(safe_text(reason))));
        }
    }
}

// Writer ownership tells us which chats would exit. Require native relationship
// evidence as well, even if all the locks belong to the same process.
fn standalone_scope(
    client: &move_client::Client,
    inventory: &Inventory,
) -> Result<BTreeSet<SessionKey>, String> {
    let keys: BTreeSet<_> = client
        .ids()
        .map(|id| SessionKey {
            native_id: id.clone(),
            ..client.primary.clone()
        })
        .collect();
    if !keys
        .iter()
        .all(|key| inventory.iter().any(|(s, _)| s.key == *key && !s.archived))
    {
        return Err("A standalone conversation is missing or archived. Chats remain open.".into());
    }
    let mut connected = BTreeSet::from([client.primary.clone()]);
    loop {
        let count = connected.len();
        for (session, attached) in inventory {
            if session.archived || !keys.contains(&session.key) {
                continue;
            }
            let parent = attached.as_ref().map(|id| SessionKey {
                native_id: id.clone(),
                ..session.key.clone()
            });
            for key in [parent, session.parent_key()].into_iter().flatten() {
                if keys.contains(&key)
                    && (connected.contains(&key) || connected.contains(&session.key))
                {
                    connected.insert(key);
                    connected.insert(session.key.clone());
                }
            }
        }
        if connected == keys {
            return Ok(keys);
        }
        if count == connected.len() {
            return Err("Standalone Codex also holds a conversation outside this family. Chats remain open.".into());
        }
    }
}

async fn plan(
    target: &SessionTarget,
    terminals: &StopTerminals,
    reporter: &mut Reporter,
) -> Result<StopPlan, String> {
    reporter.current = None;
    let source = target.source.config();
    let binary = &target.source.binary;
    let inventory =
        codex_release::stop_inventory(binary, &source, StopSelection::Pinned(&target.session))
            .await?;
    plan_from_inventory(target, terminals, reporter, inventory).await
}

async fn plan_from_inventory(
    target: &SessionTarget,
    terminals: &StopTerminals,
    reporter: &mut Reporter,
    mut inventory: Inventory,
) -> Result<StopPlan, String> {
    let source = target.source.config();
    let binary = &target.source.binary;
    let snapshot = terminals.borrow().clone();
    let mut related = BTreeSet::from([target.session.key.clone()]);
    let mut groups = BTreeMap::new();
    let mut direct = BTreeMap::new();
    let mut clients = BTreeMap::new();
    let mut external = BTreeSet::new();
    let impact = loop {
        let count = related.len();
        for (session, _) in &inventory {
            if session
                .parent_key()
                .is_some_and(|parent| related.contains(&parent))
            {
                related.insert(session.key.clone());
            }
        }
        if related.len() != count {
            continue;
        }
        let mut writers = BTreeMap::new();
        for key in &related {
            if let Ok(Some(writer)) = codex_standalone::exact_writer(&source.home, &key.native_id) {
                writers.insert(key, writer);
            }
        }
        for (current, handles, _) in &snapshot {
            if current.source_id != source.id {
                continue;
            }
            for handle in handles {
                if groups.contains_key(&handle.id)
                    || (!related.contains(current)
                        && !handle
                            .group_pid
                            .is_some_and(|pid| writers.values().any(|w| w.group == pid)))
                {
                    continue;
                }
                let evidence = match (handle.group_pid, terminals.host_pid) {
                    (Some(pid), _) => codex_standalone::group_writers(&source.home, pid)?,
                    (None, Some(host))
                        if related.contains(current)
                            && snapshot
                                .iter()
                                .filter(|(key, _, _)| key == current)
                                .map(|(_, handles, _)| handles.len())
                                .sum::<usize>()
                                == 1 =>
                    {
                        let Some(evidence) =
                            codex_standalone::legacy_group(&source.home, &current.native_id, host)?
                        else {
                            continue;
                        };
                        evidence
                    }
                    _ => continue,
                };
                let mut sharing = BTreeSet::new();
                for (id, (_, _, guardian)) in &evidence.conversations {
                    if *guardian {
                        continue;
                    }
                    let key = SessionKey {
                        native_id: id.clone(),
                        ..current.clone()
                    };
                    if !inventory.iter().any(|(s, _)| s.key == key) && key != target.session.key {
                        let Some(session) =
                            codex_release::writer_session(binary, &source, id).await?
                        else {
                            continue;
                        };
                        inventory.push(session);
                    }
                    sharing.insert(key);
                }
                if !sharing.is_empty() {
                    if !sharing.contains(current) {
                        return Err(
                            "The managed terminal no longer holds its displayed conversation."
                                .into(),
                        );
                    }
                    direct.insert(handle.id, sharing);
                }
                groups.insert(handle.id, evidence);
            }
        }
        for (key, writer) in writers {
            if writer.pid != writer.group
                || clients.contains_key(&writer.pid)
                || groups.values().any(|g| g.leader.pid == writer.group)
                || snapshot.iter().any(|(current, _, _)| current == key)
            {
                continue;
            }
            let Some(session) = inventory
                .iter()
                .find(|(s, _)| s.key == *key)
                .map(|(s, _)| s)
                .or_else(|| (target.session.key == *key).then_some(&target.session))
            else {
                continue;
            };
            if let Some(client) = move_client::inspect(binary, &source, session)? {
                if !inventory.iter().any(|(s, _)| s.key == *key) {
                    let entry = codex_release::writer_session(binary, &source, &key.native_id)
                        .await?
                        .ok_or("Missing standalone conversation.")?;
                    if entry.0.cwd != target.session.cwd
                        || entry.0.created_at != target.session.created_at
                        || entry.0.archived
                    {
                        return Err("Standalone conversation changed.".into());
                    }
                    inventory.push(entry);
                }
                external.extend(standalone_scope(&client, &inventory)?);
                clients.insert(client.group.leader.pid, client);
            }
        }
        let impact =
            impact_with_writers(&target.session, &inventory, &snapshot, &direct, &external)?;
        related.extend(impact.affected.iter().cloned());
        if related.len() == count {
            break impact;
        }
    };
    let Impact {
        affected: keys,
        agents,
        closing,
        hosted,
    } = impact;
    groups.retain(|id, _| closing.values().flatten().any(|handle| handle.id == *id));
    let mut members = Vec::new();
    for key in keys {
        let session = inventory
            .iter()
            .find(|(session, _)| session.key == key)
            .map(|(session, _)| session.clone())
            .or_else(|| (target.session.key == key).then(|| target.session.clone()))
            .ok_or("A related conversation changed.")?;
        let attached_to = inventory
            .iter()
            .find(|(s, _)| s.key == key)
            .and_then(|(_, p)| p.clone());
        reporter.current = Some(session.clone());
        let name = safe_text(&session.title);
        let agent = agents.contains(&key);
        let mut blocker = None;
        let work = codex_release::inspect_live_work(binary, &source, &session)
            .await
            .unwrap_or_else(|error| {
                blocker = Some(error);
                LiveWork::Unloaded
            });
        if attached_to.as_deref().is_some_and(|parent| {
            snapshot.iter().any(|(current, _, _)| {
                current.source_id == key.source_id && current.native_id == parent
            })
        }) && !hosted.values().any(|sessions| sessions.contains(&key))
            && (matches!(&work, LiveWork::Active(_))
                || matches!(&work, LiveWork::Idle(commands) if !commands.is_empty()))
        {
            return Err(format!(
                "Could not verify which terminal owns {name}. Chats remain open."
            ));
        }
        let writer =
            codex_standalone::exact_writer(&source.home, &key.native_id).unwrap_or_else(|error| {
                blocker = Some(error);
                None
            });
        let unverified_legacy = closing.get(&key).is_some_and(|handles| {
            handles
                .iter()
                .any(|h| h.group_pid.is_none() && !groups.contains_key(&h.id))
        });
        if unverified_legacy && (writer.is_some() || matches!(work, LiveWork::Unloaded)) {
            blocker =
                Some("Terminal host update required to verify the remaining terminal.".into());
        }
        let (loaded, turn, mut commands) = match work {
            LiveWork::Unloaded => {
                if closing.contains_key(&key) && writer.is_none() && blocker.is_none() {
                    blocker = Some(format!(
                        "Codex could not verify work in the open terminal for {name}."
                    ));
                }
                (false, None, Vec::new())
            }
            LiveWork::Active(turn) => (
                true,
                Some(turn),
                codex_release::stop_commands_inventory(binary, &source, &session)
                    .await
                    .unwrap_or_else(|error| {
                        blocker = Some(error);
                        Vec::new()
                    }),
            ),
            LiveWork::Idle(commands) => (true, None, commands),
        };
        commands.sort_by(|left, right| left.process_id.cmp(&right.process_id));
        members.push(Member {
            attached_to,
            writer,
            session,
            turn,
            commands,
            loaded,
            agent,
            blocker,
        });
    }
    reporter.current = None;
    let current = impact_with_writers(
        &target.session,
        &inventory,
        &terminals.borrow(),
        &direct,
        &external,
    )?;
    if current.hosted != hosted || current.closing != closing {
        return Err("The managed terminals changed. Review the session again.".into());
    }
    Ok(StopPlan {
        clients,
        restart: None,
        members,
        terminals: closing,
        terminal_sessions: hosted,
        snapshot: snapshot
            .into_iter()
            .filter(|(key, _, _)| related.contains(key))
            .collect(),
        groups,
    })
}

impl Member {
    fn same_identity(&self, other: &Member) -> bool {
        self.session.key == other.session.key
            && self.session.created_at == other.session.created_at
            && self.session.cwd == other.session.cwd
            && self.session.parent_key() == other.session.parent_key()
            && self.attached_to == other.attached_to
    }
}

// Once a reviewed terminal exits its side chats may disappear from the terminal scope.
// Recheck each surviving identity and its independent client before the next mutation.
async fn verify_remaining(
    target: &SessionTarget,
    terminals: &StopTerminals,
    reviewed: &StopPlan,
    remaining: &BTreeMap<SessionKey, Vec<DiscardTerminal>>,
    reporter: &mut Reporter,
) -> Result<(), String> {
    let current = plan(target, terminals, reporter).await?;
    if current
        .groups
        .iter()
        .any(|(id, group)| reviewed.groups.get(id) != Some(group))
        || current.clients != reviewed.clients
        || &current.terminals != remaining
        || current.members.iter().any(|member| {
            member.blocker.is_some()
                || member.turn.is_some()
                || !member.commands.is_empty()
                || !reviewed.members.iter().any(|previous| {
                    previous.same_identity(member)
                        && (!member.loaded || previous.loaded)
                        && (member.writer.is_none() || previous.writer == member.writer)
                })
        })
    {
        return Err("The affected chats or their work changed. Review the remaining work.".into());
    }
    reporter.current = None;
    Ok(())
}

async fn stop_work(
    target: &SessionTarget,
    member: &mut Member,
    reporter: &mut Reporter,
    completed: &mut Vec<String>,
) -> Result<(), String> {
    let binary = &target.source.binary;
    let source = target.source.config();
    if codex_standalone::exact_writer(&source.home, &member.session.key.native_id)? != member.writer
    {
        return Err("Conversation writer changed.".into());
    }
    let name = safe_text(&member.session.title);
    if let Some(turn) = &member.turn {
        reporter.step(
            &member.session,
            format!("Interrupting turn {}…", safe_text(&turn.id)),
        );
        if codex_release::interrupt_reviewed(binary, &source, &member.session, turn).await? {
            completed.push(format!("Turn interrupted in {name}."));
            codex_release::refresh_reviewed_session(binary, &source, &mut member.session).await?;
        }
    }
    member.turn = None;
    if !member.commands.is_empty() {
        if codex_standalone::exact_writer(&source.home, &member.session.key.native_id)?
            != member.writer
        {
            return Err("Conversation writer changed before stopping commands.".into());
        }
        codex_release::stop_reviewed_commands_with_progress(
            binary,
            &source,
            &member.session,
            &member.commands,
            |cmd, cleared| {
                let command = safe_text(&cmd.command);
                if cleared {
                    completed.push(format!("Command cleared in {name}: {command}."));
                } else {
                    reporter.step(&member.session, format!("Stopping command {command}…"));
                }
            },
        )
        .await?;
        // Keep the reviewed identities for post-unload command history verification.
        codex_release::refresh_reviewed_session(binary, &source, &mut member.session).await?;
    }
    Ok(())
}

fn active_reason(work: &LiveWork) -> Option<String> {
    match work {
        LiveWork::Unloaded => None,
        LiveWork::Active(turn) => Some(format!("Turn {} is active.", safe_text(&turn.id))),
        LiveWork::Idle(commands) if !commands.is_empty() => Some(format!(
            "Command {} is active.",
            safe_text(&commands[0].command)
        )),
        LiveWork::Idle(_) => Some("Still loaded.".into()),
    }
}

async fn readback(
    target: &SessionTarget,
    member: &Member,
    terminals: &StopTerminals,
    blocker: Option<&String>,
) -> Option<String> {
    let source = target.source.config();
    let key = &member.session.key;
    let work =
        codex_release::inspect_live_work(&target.source.binary, &source, &member.session).await;
    let writer = codex_standalone::exact_writer(&source.home, &key.native_id);
    let mut evidence = Vec::new();
    if let Ok(work) = &work
        && let Some(reason) = active_reason(work)
    {
        evidence.push(reason);
    }
    if let Ok(Some(owner)) = &writer {
        let kind = if crate::providers::codex::daemon_pid(&source.home) == Some(owner.pid) {
            "Shared daemon"
        } else {
            "External holder"
        };
        evidence.push(format!("{kind} (PID {}) retains the writer.", owner.pid));
    }
    if terminals
        .borrow()
        .iter()
        .any(|(current, _, _)| current == key)
    {
        evidence.push("Managed terminal still attached.".into());
    }
    let running = !evidence.is_empty();
    if let Some(reason) = blocker {
        evidence.push(reason.clone());
    }
    evidence.extend(work.err());
    evidence.extend(writer.err());
    if evidence.is_empty() {
        return None;
    }
    let status = if running {
        "Still running"
    } else {
        "Unverified"
    };
    Some(format!(
        "{status} · {} Check the client and retry Stop.",
        evidence.join(" ")
    ))
}

async fn confirmed_restart(
    target: &SessionTarget,
    approved: &daemon_restart::Review,
    snapshot: &TerminalSnapshot,
    terminals: &StopTerminals,
    reporter: &mut Reporter,
) -> Result<SingleOutcome, String> {
    let source = target.source.config();
    let binary = &target.source.binary;
    let fresh = tokio::time::timeout(
        Duration::from_secs(30),
        daemon_restart::review(binary, &source, &target.session, &approved.daemon),
    )
    .await
    .map_err(|_| "Restart review timed out. Check Codex and retry Stop.")??;
    tokio::task::yield_now().await;
    if fresh != *approved
        || !matches!(terminals.snapshot.has_changed(), Ok(false))
        || *terminals.borrow() != *snapshot
        || codex_standalone::exact_writer(&source.home, &target.session.key.native_id)?.as_ref()
            != Some(&approved.daemon)
        || reporter.sender.is_closed()
    {
        return Err(
            "Restart cancelled. Sessions, work or ownership changed. Review Stop again.".into(),
        );
    }
    for item in approved.sessions.values() {
        reporter
            .pending
            .insert(item.session.key.clone(), item.session.clone());
    }
    reporter.step(&target.session, "Restarting shared Codex daemon…".into());
    let result = daemon_restart::restart(binary, &source, approved).await;
    let loaded = codex_release::release_inventory(binary, &source).await;
    let mut released = Vec::new();
    let mut reasons = Vec::new();
    for (id, item) in &approved.sessions {
        let key = &item.session.key;
        let writer = codex_standalone::exact_writer(&source.home, id);
        let mut evidence = Vec::new();
        if loaded.as_ref().is_ok_and(|ids| ids.contains(id)) {
            evidence.push("Still loaded.".to_owned());
        }
        if let Ok(Some(owner)) = &writer {
            evidence.push(format!("PID {} retains the writer.", owner.pid));
        }
        if terminals.borrow().iter().any(|(k, _, _)| k == key) {
            evidence.push("Managed terminal still attached.".into());
        }
        let running = !evidence.is_empty();
        evidence.extend(writer.err());
        evidence.extend(loaded.as_ref().err().cloned());
        evidence.extend(result.as_ref().err().cloned());
        if evidence.is_empty() {
            reporter.stopped(&item.session);
            released.push(key.clone());
        } else {
            let status = if running {
                "Still running"
            } else {
                "Unverified"
            };
            let reason = format!(
                "{status} · Restart requested. {} Check Codex and review Stop again.",
                safe_text(&evidence.join(" "))
            );
            reporter.current = Some(item.session.clone());
            reporter.fail(&reason);
            reporter.pending.remove(key);
            reasons.push(reason);
        }
    }
    if reasons.is_empty() {
        Ok(SingleOutcome::Stopped(released))
    } else {
        Ok(SingleOutcome::Partial {
            released,
            still_loaded: reasons.len(),
            detail: reasons.join(" "),
        })
    }
}

pub(super) async fn stop(
    state: PathBuf,
    mut target: SessionTarget,
    approved: Option<StopPlan>,
    terminals: &StopTerminals,
    requests: &mpsc::UnboundedSender<CloseRequest>,
    reporter: &mut Reporter,
    completed: &mut Vec<String>,
) -> Result<SingleOutcome, String> {
    reporter
        .pending
        .insert(target.session.key.clone(), target.session.clone());
    if let Some(plan) = &approved
        && let Some(review) = &plan.restart
    {
        return confirmed_restart(&target, review, &plan.snapshot, terminals, reporter).await;
    }
    let mut reviewed = if approved.is_some() {
        plan(&target, terminals, reporter).await?
    } else {
        let inventory = codex_release::stop_inventory(
            &target.source.binary,
            &target.source.config(),
            StopSelection::Cached(&mut target.session),
        )
        .await?;
        plan_from_inventory(&target, terminals, reporter, inventory).await?
    };
    if approved
        .as_ref()
        .map_or(reviewed.needs_review(), |previous| previous != &reviewed)
    {
        return Ok(SingleOutcome::Review(state, Box::new(target), reviewed));
    }
    let source = target.source.config();
    let binary = &target.source.binary;
    let keys: Vec<_> = reviewed
        .members
        .iter()
        .map(|m| m.session.key.clone())
        .collect();
    reporter.pending = reviewed
        .members
        .iter()
        .map(|m| (m.session.key.clone(), m.session.clone()))
        .collect();
    let mut blocked = BTreeMap::new();
    let mut steps = BTreeMap::new();
    for member in &mut reviewed.members {
        let key = &member.session.key;
        if let Some(reason) = &member.blocker {
            blocked.insert(key.clone(), reason.clone());
            continue;
        }
        if member.turn.is_some() || !member.commands.is_empty() {
            let start = completed.len();
            if let Err(error) = stop_work(&target, member, reporter, completed).await {
                blocked.insert(member.session.key.clone(), error);
            }
            steps.insert(member.session.key.clone(), completed[start..].to_vec());
        }
    }
    let mut remaining = reviewed.terminals.clone();

    let mut closed_members = BTreeSet::new();
    // Validate managed sessions before disconnecting anyone. Subscribing
    // here would spend the release attempt while Codex still has a client.
    for member in &reviewed.members {
        let key = &member.session.key;
        if blocked.contains_key(key)
            || !member.loaded
            || !reviewed
                .terminal_sessions
                .values()
                .any(|shared| shared.contains(key))
        {
            continue;
        }
        reporter.step(&member.session, "Checking release…".into());
        let result = codex_release::stop_release(
            binary,
            &source,
            &member.session,
            codex_release::StopPhase::Preflight,
        )
        .await;
        if !matches!(
            result,
            Ok(ReleaseOutcome::AlreadyUnloaded
                | ReleaseOutcome::StillLoaded
                | ReleaseOutcome::SideChat(_))
        ) {
            blocked.insert(key.clone(), result_text(&result));
        }
    }

    for (key, handles) in &reviewed.terminals {
        let sharing = &reviewed.terminal_sessions[key];
        if let Err(error) =
            verify_remaining(&target, terminals, &reviewed, &remaining, reporter).await
        {
            for key in sharing {
                blocked.insert(key.clone(), error.clone());
            }
            continue;
        }
        if let Some(reason) = sharing.iter().find_map(|key| blocked.get(key).cloned()) {
            for key in sharing {
                blocked.entry(key.clone()).or_insert_with(|| reason.clone());
            }
            continue;
        }

        if let Some(member) = reviewed.members.iter().find(|m| &m.session.key == key)
            && member.writer.as_ref().is_some_and(|writer| {
                handles.iter().all(|h| {
                    reviewed.groups.get(&h.id).is_none_or(|group| {
                        // A verified managed client can own no local writers
                        // when its conversation runs in the shared daemon.
                        group.leader.pid != writer.group
                            && (!group.conversations.is_empty()
                                || crate::providers::codex::daemon_pid(&source.home)
                                    != Some(writer.pid))
                    })
                })
            })
        {
            continue;
        }

        let members = || {
            reviewed
                .members
                .iter()
                .filter(|member| sharing.contains(&member.session.key))
        };
        for member in members() {
            reporter.step(&member.session, "Closing managed terminal…".into());
        }
        let result = request_close(
            CloseCandidate {
                key: key.clone(),
                terminals: handles.clone(),
            },
            Some(CloseSnapshot {
                home: source.home.clone(),
                scoped: reviewed
                    .snapshot
                    .iter()
                    .filter(|(key, _, _)| remaining.contains_key(key))
                    .cloned()
                    .collect(),
                keys: keys.clone(),
                single_chat: sharing.len() == 1,
                groups: reviewed
                    .snapshot
                    .iter()
                    .flat_map(|(_, scoped, history)| {
                        scoped.iter().filter_map(|h| {
                            if !handles.contains(h) {
                                return None;
                            }
                            Some(crate::terminal_host::ReviewedProcess {
                                terminal: h.clone(),
                                observed_threads: history.clone(),
                                writers: reviewed.groups.get(&h.id)?.clone(),
                            })
                        })
                    })
                    .collect(),
            }),
            requests,
        )
        .await;
        if let Err(reason) = result {
            for key in sharing {
                blocked.insert(key.clone(), reason.clone());
            }
            continue;
        }
        closed_members.extend(sharing.iter().cloned());
        remaining.remove(key);
        completed.push("Managed terminal closed.".into());
    }
    // The only provider release phase. Unmanaged cached sessions and
    // successfully disconnected clients now follow the same path.
    for member in &reviewed.members {
        let key = &member.session.key;
        if !member.loaded || blocked.contains_key(key) {
            continue;
        }
        if remaining
            .keys()
            .any(|current| reviewed.terminal_sessions[current].contains(key))
        {
            blocked.insert(key.clone(), "Managed client did not disconnect.".into());
            continue;
        }
        if terminals
            .borrow()
            .iter()
            .any(|(current, _, _)| current == key)
        {
            blocked.insert(key.clone(), "A client reconnected during Stop.".into());
            continue;
        }
        let expected = match codex_standalone::exact_writer(&source.home, &key.native_id) {
            Ok(now) if now == member.writer => now,
            // A local writer can exit with the terminal. A replacement can
            // never inherit permission from the disconnected client.
            Ok(None) if closed_members.contains(key) => None,
            Err(error) => {
                blocked.insert(key.clone(), error);
                continue;
            }
            Ok(_) => {
                blocked.insert(key.clone(), "Conversation writer changed.".into());
                continue;
            }
        };
        // Capture the runtime before release. A reconnect, even under the
        // same daemon PID and thread ID, must not inherit this authorization.
        let retained = match &expected {
            Some(writer)
                if crate::providers::codex::daemon_pid(&source.home) == Some(writer.pid) =>
            {
                codex_release::retained::review(binary, &source, &member.session, writer)
                    .await
                    .ok()
            }
            _ => None,
        };
        reporter.step(&member.session, "Releasing…".into());
        let result = codex_release::stop_release(
            binary,
            &source,
            &member.session,
            codex_release::StopPhase::Release(expected.as_ref(), &member.commands),
        )
        .await;
        if matches!(result, Ok(ReleaseOutcome::StillLoaded))
            && let Some(review) = retained
        {
            reporter.step(&member.session, "Restoring retained session…".into());
            let snapshot = terminals.borrow().clone();
            if let Err(error) =
                codex_release::retained::close(&state, binary, &source, &review, || {
                    !reporter.sender.is_closed()
                        && *terminals.borrow() == snapshot
                        && !snapshot.iter().any(|(current, _, _)| current == key)
                })
                .await
            {
                blocked.insert(key.clone(), error);
            }
        }
        if key != &target.session.key
            && matches!(
                result,
                Ok(ReleaseOutcome::Released | ReleaseOutcome::AlreadyUnloaded)
            )
            && readback(&target, member, terminals, None).await.is_none()
        {
            reporter.stopped(&member.session);
        }
        if !matches!(
            result,
            Ok(ReleaseOutcome::Released
                | ReleaseOutcome::AlreadyUnloaded
                | ReleaseOutcome::StillLoaded
                | ReleaseOutcome::SideChat(_))
        ) {
            blocked.insert(key.clone(), result_text(&result));
        }
    }
    for client in reviewed.clients.values() {
        let group = &client.group;
        let affected: Vec<_> = reviewed
            .members
            .iter()
            .filter(|m| group.conversations.contains_key(&m.session.key.native_id))
            .collect();
        if affected
            .iter()
            .any(|m| blocked.contains_key(&m.session.key))
        {
            continue;
        }
        let mut verified = true;
        for member in &affected {
            if !matches!(
                codex_release::inspect_live_work(binary, &source, &member.session).await,
                Ok(LiveWork::Unloaded)
            ) {
                verified = false;
                break;
            }
        }
        if !verified
            || terminals.snapshot.has_changed().is_err()
            || reporter.sender.is_closed()
            || terminals.borrow().iter().any(|(key, handles, _)| {
                affected.iter().any(|m| m.session.key == *key)
                    || handles
                        .iter()
                        .any(|h| h.group_pid == Some(group.leader.pid))
            })
        {
            continue;
        }
        let primary = affected
            .iter()
            .find(|m| m.session.key == client.primary)
            .ok_or("Standalone client changed.")?;
        if let Err(error) = move_client::close(binary, &source, &primary.session, client).await {
            for m in affected {
                blocked.insert(m.session.key.clone(), error.clone());
            }
        } else {
            completed.push(format!(
                "Verified exit of standalone client {}.",
                group.leader.pid
            ));
        }
    }
    // A newly discovered descendant is evidence only. Never expand a running
    // operation into another termination pass, even after a reconnect.
    match plan(&target, terminals, reporter).await {
        Ok(current) => {
            for member in current.members {
                if !keys.contains(&member.session.key) {
                    blocked.insert(
                        member.session.key.clone(),
                        "A related session appeared during Stop.".into(),
                    );
                    reporter
                        .pending
                        .insert(member.session.key.clone(), member.session.clone());
                    reviewed.members.push(member);
                }
            }
        }
        Err(error) => {
            blocked
                .entry(target.session.key.clone())
                .or_insert_with(|| format!("Could not verify final family membership. {error}"));
        }
    }
    reviewed
        .members
        .sort_by_key(|m| m.session.key == target.session.key);
    let mut released = Vec::new();
    let mut reasons = BTreeMap::new();
    for member in &reviewed.members {
        let key = &member.session.key;
        reporter.current = Some(member.session.clone());
        if let Some(mut reason) = readback(&target, member, terminals, blocked.get(key)).await {
            if closed_members.contains(key) {
                reason.push_str(" Managed terminal closed.");
            }
            for step in steps.get(key).into_iter().flatten() {
                let _ = write!(reason, " {step}");
            }
            reporter.fail(&reason);
            reporter.pending.remove(key);
            reasons.insert(
                key.clone(),
                format!("{}: {reason}", safe_text(&member.session.title)),
            );
        } else {
            released.push(key.clone());
            if reporter.pending.contains_key(key) {
                reporter.stopped(&member.session);
            }
        }
    }
    if !reasons.is_empty() {
        // Only the original, still-retained daemon writer can open this review.
        // Closing the dialog drops the plan. Confirmation cannot replay Stop.
        if blocked.is_empty()
            && !terminals
                .borrow()
                .iter()
                .any(|(key, _, _)| keys.contains(key))
            && let Some(member) = reviewed.members.iter().find(|m| {
                reasons.contains_key(&m.session.key)
                    && m.writer.as_ref().is_some_and(|w| {
                        crate::providers::codex::daemon_pid(&source.home) == Some(w.pid)
                    })
            })
        {
            let writer = member.writer.as_ref().expect("retained writer");
            let check = daemon_restart::review(binary, &source, &member.session, writer).await;
            match check {
                Ok(review)
                    if reviewed.members.iter().all(|m| {
                        let item = review.sessions.get(&m.session.key.native_id);
                        if released.contains(&m.session.key) {
                            return item.is_none();
                        }
                        m.writer.as_ref() == Some(writer)
                            && item.is_some_and(|i| {
                                i.turn.is_none() && i.commands.is_empty() && i.loaded == m.loaded
                            })
                    }) =>
                {
                    let retained = SessionTarget {
                        source: target.source.clone(),
                        session: member.session.clone(),
                    };
                    reviewed.snapshot = terminals.borrow().clone();
                    reviewed.restart = Some(review);
                    return Ok(SingleOutcome::Review(state, Box::new(retained), reviewed));
                }
                result => {
                    let error = result
                        .err()
                        .unwrap_or_else(|| "Work or ownership changed.".into());
                    reporter.current = Some(member.session.clone());
                    reporter.fail(&format!(
                        "{} Restart unavailable. {} Close the owning Codex clients and retry Stop.",
                        reasons[&member.session.key],
                        safe_text(&error)
                    ));
                }
            }
        }
        return Ok(SingleOutcome::Partial {
            released,
            still_loaded: reasons.len(),
            detail: reasons.into_values().collect::<Vec<_>>().join(" "),
        });
    }
    Ok(SingleOutcome::Stopped(keys))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{ProviderId, SourceId, Subagent};

    fn session(id: &str, parent: Option<&str>) -> SessionSummary {
        SessionSummary {
            key: SessionKey {
                provider: ProviderId("codex".into()),
                source_id: SourceId("test".into()),
                native_id: id.into(),
            },
            title: id.into(),
            created_at: 1,
            updated_at: 2,
            cwd: Some("/project".into()),
            archived: false,
            can_accept_direct_input: None,
            source_kind: None,
            git: None,
            attached_to_thread_id: None,
            subagent: parent.map(|id| Subagent {
                parent_id: Some(id.into()),
                ..Default::default()
            }),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn daemon_restart_checks_support_cancellation_and_guardian_work() {
        use serde_json::json;
        use std::{
            fs,
            os::{fd::AsRawFd, unix::net::UnixListener},
        };
        let home = tempfile::tempdir().unwrap();
        let path = home.path();
        let control = path.join("app-server-control");
        fs::create_dir(&control).unwrap();
        fs::create_dir(path.join("thread-writer-locks")).unwrap();
        let mut peer = tokio::process::Command::new("python3")
            .current_dir(path)
            .kill_on_drop(true)
            .args([
                "-c",
                r#"
import socket, fcntl, pathlib, time
lock=open('thread-writer-locks/session.lock','a')
fcntl.flock(lock,fcntl.LOCK_EX)
orphan=open('thread-writer-locks/unsaved.lock','a')
fcntl.flock(orphan,fcntl.LOCK_EX)
s=socket.socket(socket.AF_UNIX)
s.bind('app-server-control/app-server-control.sock')
s.listen(100)
while not pathlib.Path('restart').exists(): time.sleep(.01)
"#,
            ])
            .spawn()
            .unwrap();
        let mut root = session("session", None);
        root.created_at = 100;
        root.cwd = Some(path.into());
        let target = SessionTarget {
            session: root.clone(),
            source: crate::folder_move::Source {
                binary: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/app-server/release_fake.py"),
                home: path.into(),
                id: root.key.source_id.clone(),
            },
        };
        let mut state = json!({"loaded":true,"cwd":path,"members":{"guard":{
            "loaded":true,"title":"Hidden","created_at":101,"source":{"subAgent":{"other":"guardian"}},
            "status":{"type":"active","activeFlags":[]},"active_turn":"one","terminals":true
        }}});
        let save = |value: &serde_json::Value| {
            fs::write(path.join("native.json"), value.to_string()).unwrap()
        };
        save(&state);
        for _ in 0..100 {
            if crate::providers::codex::daemon_pid(path) == peer.id() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let owner = codex_standalone::exact_writer(path, "session")
            .unwrap()
            .unwrap();
        let source = target.source.config();
        state["absent_thread"] = json!("unsaved");
        save(&state);
        let inventory = codex_release::stop_inventory(
            &target.source.binary,
            &source,
            StopSelection::Pinned(&root),
        )
        .await
        .unwrap();
        assert_eq!(inventory.len(), 1);
        assert_eq!(inventory[0].0.key, root.key);
        // The same lock cannot be ignored if a known child names it as a parent.
        state["members"]["child"] = json!({
            "loaded":true, "title":"Child", "created_at":102, "parentThreadId":"unsaved"
        });
        save(&state);
        let failure = codex_release::stop_inventory(
            &target.source.binary,
            &source,
            StopSelection::Pinned(&root),
        )
        .await
        .unwrap_err();
        assert!(
            failure.contains("relationship of thread unsaved"),
            "{failure}"
        );
        state["members"].as_object_mut().unwrap().remove("child");
        save(&state);
        fs::remove_file(path.join("thread-writer-locks/unsaved.lock")).unwrap();
        let inspect = || daemon_restart::review(&target.source.binary, &source, &root, &owner);
        assert!(inspect().await.err().unwrap().contains("advertise"));
        state["restart_supported"] = json!(true);
        save(&state);
        // A finished session may be unloaded with its writer still retained.
        state["loaded"] = json!(false);
        state["status"] = json!({"type":"notLoaded"});
        save(&state);
        let (sender, _live_updates) = mpsc::unbounded_channel();
        let mut reporter = Reporter::new(root.clone(), sender);
        let (_live, snapshot) = watch::channel(Vec::new());
        let terminals = StopTerminals {
            snapshot,
            host_pid: None,
        };
        let (requests, _close) = mpsc::unbounded_channel();
        let result = stop(
            path.into(),
            target.clone(),
            None,
            &terminals,
            &requests,
            &mut reporter,
            &mut Vec::new(),
        )
        .await
        .unwrap();
        let SingleOutcome::Review(_, _, plan) = result else {
            panic!("missing restart review")
        };
        assert_eq!(plan.label(), "Restart shared daemon");
        let description = plan.description();
        assert!(
            description.contains("guardian")
                && description.contains("sleep 300")
                && description.contains("one"),
            "{description}"
        );
        let approved = plan.restart.unwrap();
        assert!(approved.sessions["guard"].guardian);
        assert_eq!(approved.sessions["guard"].commands.len(), 1);
        let (_live, snapshot) = watch::channel(Vec::new());
        let terminals = StopTerminals {
            snapshot,
            host_pid: None,
        };
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut reporter = Reporter::new(root.clone(), sender);
        state["members"]["guard"]["active_turn"] = json!("two");
        save(&state);
        assert!(
            confirmed_restart(&target, &approved, &vec![], &terminals, &mut reporter)
                .await
                .is_err()
        );
        let fresh = inspect().await.unwrap();
        drop(receiver);
        assert!(
            confirmed_restart(&target, &fresh, &vec![], &terminals, &mut reporter)
                .await
                .is_err()
        );
        assert!(!path.join("restart").exists());
        let (sender, mut updates) = mpsc::unbounded_channel();
        let mut reporter = Reporter::new(root, sender);
        let replace = async {
            tokio::time::timeout(Duration::from_secs(10), peer.wait())
                .await
                .unwrap()
                .unwrap();
            fs::remove_file(control.join("app-server-control.sock")).unwrap();
            let directory = fs::File::open(control).unwrap();
            UnixListener::bind(format!(
                "/proc/self/fd/{}/app-server-control.sock",
                directory.as_raw_fd()
            ))
            .unwrap()
        };
        let empty = vec![];
        let (result, _socket) = tokio::join!(
            confirmed_restart(&target, &fresh, &empty, &terminals, &mut reporter),
            replace
        );
        assert!(matches!(result,Ok(SingleOutcome::Stopped(keys)) if keys.len()==2));
        assert_eq!(
            fs::read_to_string(path.join("restart")).unwrap(),
            "restart\n"
        );
        let mut stopped = 0;
        while let Ok((_, status)) = updates.try_recv() {
            if status == StopStatus::Stopped {
                stopped += 1;
            }
        }
        assert_eq!(stopped, 2);
    }

    fn terminal(
        id: u64,
        current: &SessionSummary,
        launch: &SessionSummary,
    ) -> (SessionKey, Vec<DiscardTerminal>, Vec<Thread>) {
        (
            current.key.clone(),
            vec![DiscardTerminal {
                group_pid: None,
                id,
                title: current.title.clone(),
                folder: "/project".into(),
                key: Some(launch.key.clone()),
                owned: true,
            }],
            vec![],
        )
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn release_family_once_even_with_a_finished_writer_and_pending_approval() {
        use serde_json::json;
        use std::{fs, os::fd::AsRawFd};
        let home = tempfile::tempdir().unwrap();
        let path = home.path();
        let initial = json!({
            "cwd": path, "loaded": false, "title":"Parent",
            "members": {
                "pending": {"title":"Pending", "parentThreadId":"session", "created_at":101,
                    "loaded":true,"status":{"type":"active","activeFlags":["waitingOnApproval"]},"active_turn":"pending-turn"},
                "finished": {"title":"Finished", "parentThreadId":"session","created_at":102, "loaded":false},
                "command": {"title":"Command", "parentThreadId":"session","created_at":103, "loaded":true, "terminals":true}
            }
        });
        fs::write(path.join("native.json"), initial.to_string()).unwrap();
        fs::create_dir(path.join("thread-writer-locks")).unwrap();
        let lock = fs::File::create(path.join("thread-writer-locks/finished.lock")).unwrap();
        // SAFETY: the disposable fixture owns this open lock file.
        assert_eq!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        let mut root = session("session", None);
        root.created_at = 100;
        root.updated_at = 200;
        root.cwd = Some(path.into());
        let target = SessionTarget {
            session: root.clone(),
            source: crate::folder_move::Source {
                binary: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/app-server/release_fake.py"),
                home: path.into(),
                id: root.key.source_id.clone(),
            },
        };
        let (_live, snapshot) = watch::channel(Vec::new());
        let terminals = StopTerminals {
            snapshot,
            host_pid: None,
        };
        let (requests, mut close) = mpsc::unbounded_channel();
        for first in [true, false] {
            let (sender, mut progress) = mpsc::unbounded_channel();
            let mut reporter = Reporter::new(root.clone(), sender);
            let result = stop(
                path.into(),
                target.clone(),
                None,
                &terminals,
                &requests,
                &mut reporter,
                &mut Vec::new(),
            )
            .await
            .unwrap();
            let updates: Vec<_> = std::iter::from_fn(|| progress.try_recv().ok())
                .map(|(s, status)| (s.key.native_id, status))
                .collect();
            assert!(
                updates.contains(&("session".into(), StopStatus::Stopped)),
                "{updates:?}"
            );
            if first {
                assert!(
                    matches!(
                        result,
                        SingleOutcome::Partial {
                            still_loaded: 1,
                            ..
                        }
                    ),
                    "{updates:?}"
                );
                assert!(updates.iter().any(|(id,state)| id=="finished" && matches!(state,StopStatus::Failed(reason) if reason.starts_with("Still running"))));
                // SAFETY: the fixture still owns the same open descriptor.
                assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) }, 0);
            } else {
                assert!(matches!(result, SingleOutcome::Stopped(_)), "{updates:?}");
            }
            assert!(close.try_recv().is_err());
            let log = fs::read_to_string(path.join("live_requests.jsonl")).unwrap();
            for (method, count) in [
                ("turn/interrupt", 1),
                ("thread/backgroundTerminals/terminate", 1),
                ("thread/unsubscribe", 2),
            ] {
                assert_eq!(log.matches(method).count(), count, "{updates:?}");
            }
        }
    }

    #[test]
    fn progress_names_the_child_and_preserves_individual_outcomes() {
        let root = session("Parent", None);
        let first = session("Build agent", Some("Parent"));
        let second = session("Review agent", Some("Parent"));
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut reporter = Reporter::new(root.clone(), sender);

        reporter.step(&first, "Releasing…".into());
        reporter.stopped(&first);
        reporter.step(&second, "Releasing…".into());
        reporter.fail("Command still running");
        let updates: Vec<_> = std::iter::from_fn(|| receiver.try_recv().ok())
            .map(|(session, status)| (session.key, status))
            .collect();
        assert_eq!(
            updates,
            vec![
                (first.key.clone(), StopStatus::Progress("Releasing…".into())),
                (
                    root.key.clone(),
                    StopStatus::Progress("Stopping Build agent…".into())
                ),
                (first.key, StopStatus::Stopped),
                (
                    second.key.clone(),
                    StopStatus::Progress("Releasing…".into())
                ),
                (
                    root.key,
                    StopStatus::Progress("Stopping Review agent…".into())
                ),
                (
                    second.key,
                    StopStatus::Failed("Command still running".into())
                ),
            ]
        );
    }

    #[test]
    fn unloaded_parent_scope_includes_nested_agents_without_a_terminal() {
        let root = session("root", None);
        let child = session("child", Some("root"));
        let mut grandchild = session("grandchild", Some("child"));
        grandchild.cwd = Some("/other/worktree".into());
        let inventory = vec![(grandchild.clone(), None), (child.clone(), None)];
        let Impact {
            affected,
            agents,
            closing: terminals,
            ..
        } = impact(&root, &inventory, &vec![]).unwrap();
        assert_eq!(
            affected,
            BTreeSet::from([root.key.clone(), child.key.clone(), grandchild.key.clone()])
        );
        assert_eq!(agents, BTreeSet::from([child.key.clone(), grandchild.key]));
        assert!(terminals.is_empty());
        let Impact {
            agents, affected, ..
        } = impact(&child, &inventory, &vec![]).unwrap();
        assert!(!agents.contains(&child.key));
        assert!(!affected.contains(&root.key));
        assert_eq!(affected.len(), 2);
    }

    #[test]
    fn direct_writers_and_live_attachments_are_reviewed_together() {
        let root = session("root", None);
        let attached = session("attached", None);
        let writer = session("writer", None);
        let loaded = vec![
            (root.clone(), None),
            (attached.clone(), Some("root".into())),
            (writer.clone(), None),
        ];
        let terminals = vec![terminal(1, &attached, &root)];
        let direct = BTreeMap::from([(
            1,
            BTreeSet::from([attached.key.clone(), writer.key.clone()]),
        )]);
        let affected = impact_with_writers(&writer, &loaded, &terminals, &direct, &BTreeSet::new())
            .unwrap()
            .affected;
        assert_eq!(
            affected,
            BTreeSet::from([root.key, attached.key, writer.key])
        );
    }

    #[test]
    fn attached_chats_use_observed_terminal_identities_for_both_directions() {
        let root = session("root", None);
        let side = session("side", None);
        let inventory = vec![(root.clone(), None), (side.clone(), Some("root".into()))];
        let shared = vec![terminal(1, &side, &root)];
        for selected in [&side, &root] {
            let Impact {
                affected, closing, ..
            } = impact(selected, &inventory, &shared).unwrap();
            assert_eq!(
                affected,
                BTreeSet::from([root.key.clone(), side.key.clone()])
            );
            assert_eq!(closing[&side.key][0].id, 1);
        }
        let independent = vec![terminal(1, &root, &root), terminal(2, &side, &side)];
        for selected in [&side, &root] {
            let Impact {
                affected, closing, ..
            } = impact(selected, &inventory, &independent).unwrap();
            assert_eq!(affected, BTreeSet::from([selected.key.clone()]));
            assert_eq!(closing.len(), 1);
        }
        assert!(
            impact(&root, &inventory, &vec![terminal(1, &root, &root)])
                .unwrap_err()
                .contains("side")
        );
    }
}
