use super::*;
use crate::inline_terminal::titles::Thread;
use crate::providers::codex_standalone::{self, GroupWriters};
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
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct StopPlan {
    members: Vec<Member>,
    terminals: BTreeMap<SessionKey, Vec<DiscardTerminal>>,
    groups: BTreeMap<u64, GroupWriters>,
    snapshot: TerminalSnapshot,
    terminal_sessions: BTreeMap<SessionKey, BTreeSet<SessionKey>>,
}

impl StopPlan {
    fn needs_review(&self) -> bool {
        self.members.iter().filter(|m| !m.agent).count() > 1
    }

    pub(super) fn label(&self) -> String {
        match self.members.len() {
            1 => "Stop".into(),
            2 => "Stop both chats".into(),
            n => format!("Stop all {n} chats"),
        }
    }

    pub(super) fn description(&self) -> String {
        let mut body = String::from(
            "Review the chats and work that will stop together. Saved conversations remain available.\n",
        );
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
) -> Result<Impact, String> {
    // A PTY can display several attached chats. Resolve abbreviated titles only when unique
    // among loaded conversations from that source. A separately hosted chat keeps its client.
    let mut affected = BTreeSet::from([selected.key.clone()]);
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
    impact_with_writers(selected, loaded, terminals, &BTreeMap::new())
}

pub(super) struct Reporter {
    root: SessionSummary,
    sender: mpsc::UnboundedSender<StopUpdate>,
    current: Option<SessionSummary>,
}

impl Reporter {
    pub(super) fn new(root: SessionSummary, sender: mpsc::UnboundedSender<StopUpdate>) -> Self {
        Self {
            root,
            sender,
            current: None,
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
        if session.key != self.root.key {
            let _ = self.sender.send((session.clone(), StopStatus::Stopped));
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

async fn plan(
    target: &SessionTarget,
    terminals: &StopTerminals,
    reporter: &mut Reporter,
) -> Result<StopPlan, String> {
    reporter.current = None;
    let source = target.source.config();
    let binary = &target.source.binary;
    let mut inventory = codex_release::stop_inventory(binary, &source, &target.session).await?;
    let snapshot = terminals.borrow().clone();
    let mut related = BTreeSet::from([target.session.key.clone()]);
    let mut groups = BTreeMap::new();
    let mut direct = BTreeMap::new();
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
        let mut writer_groups = BTreeSet::new();
        for key in &related {
            if let Some(writer) = codex_standalone::exact_writer(&source.home, &key.native_id)? {
                writer_groups.insert(writer.group);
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
                            .is_some_and(|pid| writer_groups.contains(&pid)))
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
        let impact = impact_with_writers(&target.session, &inventory, &snapshot, &direct)?;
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
        let work = codex_release::inspect_live_work(binary, &source, &session)
            .await
            .map_err(|error| format!("{name}: {error}"))?;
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
        let writer = codex_standalone::exact_writer(&source.home, &key.native_id)?;
        let unverified_legacy = closing.get(&key).is_some_and(|handles| {
            handles
                .iter()
                .any(|h| h.group_pid.is_none() && !groups.contains_key(&h.id))
        });
        if unverified_legacy && (writer.is_some() || matches!(work, LiveWork::Unloaded)) {
            return Err("Terminal host update required to verify the remaining terminal.".into());
        }
        let (loaded, turn, mut commands) = match work {
            LiveWork::Unloaded => {
                if closing.contains_key(&key) && writer.is_none() {
                    return Err(format!(
                        "Codex could not verify work in the open terminal for {name}."
                    ));
                }
                if agent && let Some(writer) = &writer {
                    let observed = codex_standalone::snapshot(&source);
                    if !observed
                        .get(&key)
                        .is_some_and(|o| o.status == crate::domain::RuntimeStatus::Idle)
                    {
                        return Err(format!(
                            "{name} needs attention. Could not verify an idle child at PID {}.",
                            writer.pid
                        ));
                    }
                }
                (false, None, Vec::new())
            }
            LiveWork::Active(turn) if !agent => (
                true,
                Some(turn),
                codex_release::stop_commands_inventory(binary, &source, &session).await?,
            ),
            LiveWork::Active(_) => {
                return Err(format!(
                    "{name} needs attention. The child agent has an active turn."
                ));
            }
            LiveWork::Idle(commands) if agent && !commands.is_empty() => {
                return Err(format!(
                    "{name} needs attention. The child agent has background commands."
                ));
            }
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
        });
    }
    reporter.current = None;
    let current = impact_with_writers(&target.session, &inventory, &terminals.borrow(), &direct)?;
    if current.hosted != hosted || current.closing != closing {
        return Err("The managed terminals changed. Review the session again.".into());
    }
    Ok(StopPlan {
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
        || &current.terminals != remaining
        || current.members.iter().any(|member| {
            member.turn.is_some()
                || !member.commands.is_empty()
                || !reviewed.members.iter().any(|previous| {
                    previous.same_identity(member)
                        || (!member.loaded && previous.session.key == member.session.key)
                })
        })
    {
        return Err("The affected chats or their work changed. Review the remaining work.".into());
    }
    let inventory = codex_release::stop_inventory(
        &target.source.binary,
        &target.source.config(),
        &target.session,
    )
    .await?;
    for previous in &reviewed.members {
        let key = &previous.session.key;
        reporter.current = Some(previous.session.clone());
        if let Some((now, parent)) = inventory.iter().find(|(session, _)| &session.key == key)
            && (now.created_at != previous.session.created_at
                || now.cwd != previous.session.cwd
                || now.parent_key() != previous.session.parent_key()
                || parent != &previous.attached_to)
        {
            return Err(format!(
                "{} changed during the stop.",
                safe_text(&previous.session.title)
            ));
        }
        let handles: Vec<_> = terminals
            .borrow()
            .iter()
            .filter(|(current, _, _)| current == key)
            .flat_map(|(_, handles, _)| handles.iter().cloned())
            .collect();
        if handles.len() != remaining.get(key).map_or(0, Vec::len)
            || handles
                .iter()
                .any(|handle| !remaining.get(key).is_some_and(|old| old.contains(handle)))
        {
            return Err(format!(
                "The terminal for {} changed during the stop.",
                safe_text(&previous.session.title)
            ));
        }
    }
    reporter.current = None;
    Ok(())
}

async fn reconcile_member(
    target: &SessionTarget,
    attempted: bool,
    terminals: &StopTerminals,
) -> Result<Option<String>, String> {
    let session = &target.session;
    let source = target.source.config();
    let binary = &target.source.binary;
    let key = &session.key;
    if !attempted {
        match codex_release::inspect_live_work(binary, &source, session).await? {
            LiveWork::Unloaded => {}
            LiveWork::Idle(commands) if commands.is_empty() => {
                let outcome =
                    codex_release::release_session_idle(binary, &source, session, true).await?;
                if !matches!(outcome, ReleaseOutcome::StillLoaded) {
                    checked_outcome(Ok(outcome))?;
                }
            }
            _ => {
                return Err(format!(
                    "{} changed before release.",
                    safe_text(&session.title)
                ));
            }
        }
    }
    let runtime = codex_release::inspect_live_work(binary, &source, session).await?;
    let writer = codex_standalone::exact_writer(&source.home, &key.native_id)?;
    let live = terminals.borrow();
    let managed = live.iter().any(|(current, _, _)| current == key);
    if let Some(writer) = writer {
        if live
            .iter()
            .flat_map(|(_, handles, _)| handles)
            .any(|h| h.group_pid == Some(writer.group))
        {
            Ok(Some(format!(
                "Managed holder changed (PID {}).",
                writer.pid
            )))
        } else {
            Ok(Some(format!(
                "External holder (PID {}) still holds {}. Provider release checked.",
                writer.pid,
                safe_text(&session.title)
            )))
        }
    } else if managed {
        Ok(Some("Managed terminal still attached.".into()))
    } else if matches!(runtime, LiveWork::Unloaded) {
        Ok(None)
    } else {
        Ok(Some("Still loaded".into()))
    }
}

pub(super) async fn stop(
    state: PathBuf,
    target: SessionTarget,
    approved: Option<StopPlan>,
    terminals: &StopTerminals,
    requests: &mpsc::UnboundedSender<CloseRequest>,
    reporter: &mut Reporter,
    completed: &mut Vec<String>,
) -> Result<SingleOutcome, String> {
    let mut reviewed = plan(&target, terminals, reporter).await?;
    if approved
        .as_ref()
        .map_or(reviewed.needs_review(), |previous| previous != &reviewed)
    {
        return Ok(SingleOutcome::Review(state, Box::new(target), reviewed));
    }
    let source = target.source.config();
    let binary = &target.source.binary;
    for index in 0..reviewed.members.len() {
        if !completed.is_empty()
            && (reviewed.members[index].turn.is_some()
                || !reviewed.members[index].commands.is_empty())
        {
            let current = plan(&target, terminals, reporter).await?;
            if current != reviewed {
                return Err(
                    "The affected chats or their work changed. Review the remaining work.".into(),
                );
            }
        }
        let member = &mut reviewed.members[index];
        let name = safe_text(&member.session.title);
        if let Some(turn) = &member.turn {
            reporter.step(
                &member.session,
                format!("Interrupting turn {}…", safe_text(&turn.id)),
            );
            if codex_release::interrupt_reviewed(binary, &source, &member.session, turn).await? {
                completed.push(format!("Turn interrupted in {name}."));
                codex_release::refresh_reviewed_session(binary, &source, &mut member.session)
                    .await?;
            }
        }
        member.turn = None;
        if !member.commands.is_empty() {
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
            member.commands.clear();
            codex_release::refresh_reviewed_session(binary, &source, &mut member.session).await?;
        }
    }
    let keys: Vec<_> = reviewed
        .members
        .iter()
        .map(|m| m.session.key.clone())
        .collect();
    let latest = plan(&target, terminals, reporter).await?;
    if latest.members.len() != reviewed.members.len()
        || latest
            .members
            .iter()
            .zip(&reviewed.members)
            .any(|(now, previous)| {
                !previous.same_identity(now)
                    || now.writer != previous.writer
                    || now.turn.is_some()
                    || !now.commands.is_empty()
            })
        || latest.terminal_sessions != reviewed.terminal_sessions
        || latest.snapshot != reviewed.snapshot
        || latest.groups != reviewed.groups
        || latest.terminals != reviewed.terminals
    {
        if completed.is_empty() {
            return Ok(SingleOutcome::Review(state, Box::new(target), latest));
        }
        return Err("The affected chats or their work changed. Review the remaining work.".into());
    }
    let mut remaining = reviewed.terminals.clone();
    let mut attempted = BTreeSet::new();
    let mut blocked = BTreeMap::new();
    let mut closed_members = BTreeSet::new();
    // Release an attached provider client once, then reconcile the exact writer.
    // A permissions or identity error here must leave the terminal running.
    for member in &reviewed.members {
        if member.writer.is_none() {
            continue;
        }
        reporter.step(&member.session, "Releasing…".into());
        let result =
            codex_release::release_session_idle(binary, &source, &member.session, true).await;
        if !matches!(
            result,
            Ok(ReleaseOutcome::Released
                | ReleaseOutcome::AlreadyUnloaded
                | ReleaseOutcome::StillLoaded
                | ReleaseOutcome::SideChat(_))
        ) {
            blocked.insert(member.session.key.clone(), result_text(&result));
        }
        attempted.insert(member.session.key.clone());
    }

    for (key, handles) in &reviewed.terminals {
        if !attempted.is_empty() || remaining.len() < reviewed.terminals.len() {
            verify_remaining(&target, terminals, &reviewed, &remaining, reporter).await?;
        }
        let sharing = &reviewed.terminal_sessions[key];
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
    reviewed
        .members
        .sort_by_key(|member| (member.session.key == target.session.key, !member.agent));
    let mut retained = BTreeSet::new();
    let mut released = Vec::new();
    let mut reasons = BTreeMap::new();
    for member in &reviewed.members {
        if reviewed.members.len() > 1
            && let Err(error) =
                verify_remaining(&target, terminals, &reviewed, &remaining, reporter).await
        {
            let Some(failed) = reporter
                .current
                .as_ref()
                .filter(|s| closed_members.contains(&s.key))
            else {
                return Err(error);
            };
            // A closed terminal can leave its provider unreadable. Release an
            // independent idle sibling through its own identity-checked request.
            blocked.insert(
                failed.key.clone(),
                format!("Terminal closed · session unverified. {error}"),
            );
            if failed.key != member.session.key
                && (!member.agent || remaining.contains_key(&member.session.key))
            {
                blocked
                    .entry(member.session.key.clone())
                    .or_insert_with(|| format!("Could not verify the remaining family. {error}"));
            }
        }
        let name = safe_text(&member.session.title);
        reporter.step(&member.session, "Releasing…".into());
        let session = SessionTarget {
            session: member.session.clone(),
            source: target.source.clone(),
        };
        let reason = if let Some(reason) = blocked.get(&member.session.key) {
            Some(reason.clone())
        } else {
            match reconcile_member(
                &session,
                attempted.contains(&member.session.key)
                    && !closed_members.contains(&member.session.key),
                terminals,
            )
            .await
            {
                Ok(Some(reason)) if closed_members.contains(&member.session.key) => {
                    Some(format!("Terminal closed · {reason}"))
                }
                Ok(reason) => reason,
                Err(error) if closed_members.contains(&member.session.key) => {
                    Some(format!("Terminal closed · session unverified. {error}"))
                }
                Err(error) => Some(error),
            }
        };
        if let Some(mut reason) = reason {
            for step in completed
                .iter()
                .filter(|step| !step.starts_with("Stopped "))
            {
                let _ = write!(reason, " {step}");
            }
            reporter.fail(&reason);
            reasons.insert(
                member.session.key.clone(),
                if reviewed.members.len() == 1 {
                    reason.clone()
                } else {
                    format!("{name}: {reason}")
                },
            );
            retained.insert(member.session.key.clone());
            continue;
        }
        if member.loaded || member.writer.is_some() {
            released.push(member.session.key.clone());
        }
        reporter.stopped(&member.session);
        completed.push(format!("Stopped {name}."));
    }
    if reviewed.members.len() > 1 {
        let remaining = match plan(&target, terminals, reporter).await {
            Ok(remaining) => Some(remaining),
            Err(_)
                if reporter
                    .current
                    .as_ref()
                    .is_some_and(|s| retained.contains(&s.key)) =>
            {
                None
            }
            Err(error) => return Err(error),
        };
        if let Some(member) = remaining
            .as_ref()
            .into_iter()
            .flat_map(|plan| &plan.members)
            .find(|m| (m.loaded || m.writer.is_some()) && !retained.contains(&m.session.key))
        {
            reporter.current = Some(member.session.clone());
            return Err(format!(
                "{} is still open. Review the family again.",
                safe_text(&member.session.title)
            ));
        }
        // A client can disconnect while its siblings are stopping. Verify that
        // outcome without issuing a second release request.
        for member in &reviewed.members {
            let key = &member.session.key;
            if !retained.contains(key)
                || blocked.contains_key(key)
                || terminals
                    .borrow()
                    .iter()
                    .any(|(current, _, _)| current == key)
                || remaining.as_ref().is_none_or(|plan| {
                    plan.members
                        .iter()
                        .any(|m| m.loaded && &m.session.key == key)
                })
            {
                continue;
            }
            let session = SessionTarget {
                session: member.session.clone(),
                source: target.source.clone(),
            };
            if matches!(
                passive_release_result(&session).await?,
                ReleaseOutcome::AlreadyUnloaded
            ) {
                retained.remove(key);
                reasons.remove(key);
                if member.loaded {
                    released.push(key.clone());
                }
                reporter.stopped(&member.session);
            }
        }
    }
    if !retained.is_empty() {
        return Ok(SingleOutcome::Partial {
            released,
            still_loaded: retained.len(),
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
            subagent: parent.map(|id| Subagent {
                parent_id: Some(id.into()),
                ..Default::default()
            }),
        }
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
        let grandchild = session("grandchild", Some("child"));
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
        let Impact { agents, .. } = impact(&child, &inventory, &vec![]).unwrap();
        assert!(!agents.contains(&child.key));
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
        let affected = impact_with_writers(&writer, &loaded, &terminals, &direct)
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
