//! Verified standalone client lifecycle shared by Delete and relocation.
use super::*;
use crate::{
    browser::safe_text,
    domain::SessionSummary,
    family_inventory::{Member, Relation},
};

#[derive(Debug, PartialEq, Eq)]
pub struct Review {
    pub(crate) client: Client,
    target: PathBuf,
    affected: Vec<Member>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Client {
    pub(crate) primary: SessionKey,
    pub(crate) group: GroupWriters,
    helpers: BTreeMap<u32, (Process, String)>,
    updated: i64,
}

impl Client {
    pub(crate) fn ids(&self) -> impl Iterator<Item = &String> {
        self.group
            .conversations
            .iter()
            .filter(|(_, (_, _, guardian))| !guardian)
            .map(|(id, _)| id)
    }
    pub(crate) fn requires_review(&self) -> bool {
        !self.helpers.is_empty() || self.ids().count() > 1
    }
    pub(crate) fn summary(&self) -> String {
        let mut text = format!(
            "Standalone Codex (PID {}). Save any unsent input before closing.\n",
            self.group.leader.pid
        );
        for (pid, (_, name)) in &self.helpers {
            text.push_str(&format!("Client helper: {name} (PID {pid})\n"));
        }
        text
    }

    // The caller rediscovers the native family on confirmation. A shared
    // process alone never establishes that another conversation may close.
    pub(crate) fn review(self, members: &[Member], target: &Path) -> Result<Review, String> {
        let mut affected = Vec::new();
        for (id, (_, _, guardian)) in &self.group.conversations {
            if *guardian {
                continue;
            }
            let Some(member) = members.iter().find(|m| m.session.key.native_id == *id) else {
                return Err(format!(
                    "Standalone Codex (PID {}) also holds conversation {id} outside this move. Close the client manually to continue.",
                    self.group.leader.pid
                ));
            };
            if member.session.archived
                || member.target != target
                || member.session.cwd.as_ref() == Some(&member.target)
            {
                return Err(format!(
                    "Conversation {id} shares this client but is not moving to this destination. Close the client manually to continue."
                ));
            }
            affected.push(member.clone());
        }
        Ok(Review {
            client: self,
            target: target.into(),
            affected,
        })
    }
}

impl Review {
    pub(crate) fn target(&self) -> &Path {
        &self.target
    }
    pub(crate) fn description(&self) -> String {
        let mut message = String::from("Closing this client may close its terminal.\n");
        for member in &self.affected {
            let kind = match member.relation {
                Relation::Root => continue,
                Relation::Attached => "side chat",
                Relation::Spawned => "agent",
            };
            message.push_str(&format!(
                "Also closes {kind}: {} ({})\n",
                safe_text(&member.session.title),
                safe_text(&member.session.key.native_id)
            ));
        }
        if self.client.group.conversations.len() > self.affected.len() {
            message.push_str(&format!(
                "Internal guardians: {}\n",
                self.client.group.conversations.len() - self.affected.len()
            ));
        }
        message.push_str(&self.client.summary());
        message.push_str("\nTracr will verify release and show a new move review. The folder stays unchanged until you confirm the move.");
        message
    }
}

#[cfg(unix)]
fn helpers(proc: &Path) -> Option<BTreeMap<u32, (Process, String)>> {
    let mut found = BTreeMap::new();
    for task in fs::read_dir(proc.join("task")).ok()? {
        for id in fs::read_to_string(task.ok()?.path().join("children"))
            .ok()?
            .split_whitespace()
        {
            let pid = id.parse().ok()?;
            let child = Path::new("/proc").join(id);
            let args = fs::read(child.join("cmdline")).ok()?;
            if args.is_empty() && zombie(&child) {
                continue;
            }
            let exe = fs::read_link(child.join("exe")).ok()?;
            let argv = args
                .split(|&b| b == 0)
                .skip(1)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>();
            let name = match (exe.file_name()?.to_str()?, argv.as_slice()) {
                ("node_repl", [] | [b"--require-browser-access"]) => "Node REPL",
                ("node", [b"./mcp/server.mjs"]) => "MCP server",
                ("codex-code-mode-host", [b"--listen", b"grpc+stdio://"]) => "Codex code mode",
                _ => return None,
            };
            if !no_children(&child) {
                return None;
            }
            found.insert(pid, (process(pid).ok()?, name.to_owned()));
        }
    }
    Some(found)
}

#[cfg(unix)]
pub(crate) fn inspect(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
) -> Result<Option<Client>, String> {
    let id = &session.key.native_id;
    if session.archived || session.key.source_id != source.id {
        return Ok(None);
    }
    let Some(writer) = exact_writer(&source.home, id)? else {
        return Ok(None);
    };
    if super::super::codex::daemon_pid(&source.home) == Some(writer.pid) {
        return Ok(None);
    }
    let Some(proc) = interactive_client(binary, source, &writer) else {
        return Ok(None);
    };
    let group = group_writers(&source.home, writer.pid)?;
    if group.leader != writer || !matches!(group.conversations.get(id), Some((_, _, false))) {
        return Err("The selected writer changed. Review the session again.".into());
    }
    let observed = observe_writers(
        source,
        || client_writers(writer.pid),
        &mut Rollouts::default(),
    );
    let caller = std::env::var("CODEX_THREAD_ID").ok();
    for (key, (_, owner, guardian)) in &group.conversations {
        if owner != &writer {
            return Err(format!(
                "Another process holds conversation {key}. Check the owning client."
            ));
        }
        if *guardian {
            continue;
        }
        if caller.as_ref() == Some(key) {
            return Err(
                "This action would close the requesting chat. Start it from a separate terminal."
                    .into(),
            );
        }
        let session_key = SessionKey {
            native_id: key.clone(),
            ..session.key.clone()
        };
        match observed.get(&session_key) {
            Some(obs) if obs.status == RuntimeStatus::Idle => {}
            Some(_) => {
                return Err(format!(
                    "Conversation {key} in standalone Codex (PID {}) is busy. Finish its work before closing.",
                    writer.pid
                ));
            }
            None => {
                return Err(format!(
                    "Cannot verify activity for writer {key} in standalone Codex (PID {}). Check the owning client.",
                    writer.pid
                ));
            }
        }
    }
    Ok(Some(Client {
        primary: session.key.clone(),
        group,
        helpers: helpers(&proc).ok_or_else(|| {
            format!("Standalone Codex (PID {}) has an unverified subprocess. Check its commands before closing.",writer.pid)
        })?,
        updated: session.updated_at,
    }))
}

#[cfg(windows)]
pub(crate) fn inspect(
    _: &Path,
    _: &SourceConfig,
    _: &SessionSummary,
) -> Result<Option<Client>, String> {
    Ok(None)
}

#[cfg(unix)]
pub(crate) async fn close(
    binary: &Path,
    source: &SourceConfig,
    session: &SessionSummary,
    client: &Client,
) -> Result<(), String> {
    signal_verified(&client.group, || {
        if inspect(binary, source, session)?.as_ref() != Some(client) {
            return Err("Standalone client or work changed. Review the session again.".into());
        }
        Ok(())
    })?;
    // Kernel lock attribution can disappear during exit before the final
    // descriptor closes. Only an observed free lock counts as release.
    for _ in 0..100 {
        if exited(&client.group.leader)
            && client.helpers.values().all(|(process, _)| exited(process))
            && client
                .group
                .conversations
                .keys()
                .all(|id| matches!(exact_writer(&source.home, id), Ok(None)))
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(
        "Could not verify standalone client exit and writer release. Check the owning client."
            .into(),
    )
}

#[cfg(windows)]
pub(crate) async fn close(
    _: &Path,
    _: &SourceConfig,
    _: &SessionSummary,
    _: &Client,
) -> Result<(), String> {
    Err("Standalone client verification unavailable.".into())
}
