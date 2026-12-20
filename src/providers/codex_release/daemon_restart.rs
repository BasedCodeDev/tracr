//! A restart affects the whole Codex home, including hidden guardian sessions.
use super::*;
use crate::providers::{
    codex,
    codex_standalone::{self, Process, exact_writer},
};
use tokio::process::Command;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Affected {
    pub session: SessionSummary,
    pub turn: Option<ActiveTurn>,
    pub commands: Vec<Terminal>,
    pub guardian: bool,
    pub loaded: bool,
    writer: Option<Process>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Review {
    pub daemon: Process,
    pub sessions: BTreeMap<String, Affected>,
}

fn command(binary: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(binary);
    cmd.args(["app-server", "daemon", "restart"])
        .env("CODEX_HOME", home)
        .current_dir(home)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    cmd
}

fn owner(home: &Path) -> Result<Process, String> {
    let pid = codex::daemon_pid(home).ok_or("Cannot verify the daemon control socket.")?;
    #[cfg(unix)]
    return codex_standalone::process(pid).map_err(|e| e.to_string());
    #[cfg(windows)]
    {
        let _ = pid;
        Err("Restart requires verified process identity.".into())
    }
}

async fn writers(home: &Path, daemon: &Process) -> Result<HashSet<String>, String> {
    let home = home.to_owned();
    let daemon = daemon.clone();
    tokio::task::spawn_blocking(move || {
        let mut ids = HashSet::new();
        for id in codex_standalone::writer_ids(&home, true)? {
            if exact_writer(&home, &id)?.as_ref() == Some(&daemon) {
                ids.insert(id);
            }
        }
        Ok(ids)
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(crate) async fn review(
    binary: &Path,
    source: &SourceConfig,
    retained: &SessionSummary,
    expected: &Process,
) -> Result<Review, String> {
    let home = &source.home;
    let daemon = owner(home)?;
    if daemon != *expected
        || exact_writer(home, &retained.key.native_id)?.as_ref() != Some(expected)
    {
        return Err("The retained writer changed.".into());
    }
    let help = command(binary, home)
        .arg("--help")
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !help.status.success()
        || !String::from_utf8_lossy(&help.stdout).contains("app-server daemon restart")
    {
        return Err("This Codex version does not advertise daemon restart.".into());
    }
    let mut client = checked_client(binary, source, retained).await?;
    let locked = writers(home, &daemon).await?;
    let loaded = loaded_ids(&mut client, None).await?;
    let mut sessions = BTreeMap::new();
    for id in loaded.union(&locked) {
        let thread = live_thread(&mut client, id).await?;
        if id == &retained.key.native_id {
            verify_identity(&thread, retained)?;
        }
        let turn = match RuntimeStatus::from_codex(thread.get("status")) {
            RuntimeStatus::Idle if loaded.contains(id) => None,
            RuntimeStatus::Unloaded if !loaded.contains(id) => None,
            status @ (RuntimeStatus::Running | RuntimeStatus::Waiting { .. })
                if loaded.contains(id) =>
            {
                Some(active_turn(&mut client, id, status).await?)
            }
            _ => return Err(format!("Cannot verify work in {id}.")),
        };
        let commands = if loaded.contains(id) {
            codex_terminals::list(&mut client, id).await?
        } else {
            Vec::new()
        };
        let writer = exact_writer(home, id)?;
        if writer.as_ref().is_some_and(|w| w != &daemon) || writer.is_some() != locked.contains(id)
        {
            return Err("Writer ownership is uncertain.".into());
        }
        let guardian = codex::is_guardian(&thread);
        let archived = thread["path"]
            .as_str()
            .is_some_and(|p| Path::new(p).starts_with(home.join("archived_sessions")));
        let session =
            CodexProvider::summary(source, thread, archived).map_err(|e| e.to_string())?;
        sessions.insert(
            id.clone(),
            Affected {
                session,
                turn,
                commands,
                guardian,
                loaded: loaded.contains(id),
                writer,
            },
        );
    }
    if !locked.contains(&retained.key.native_id)
        || writers(home, &daemon).await? != locked
        || loaded_ids(&mut client, None).await? != loaded
        || owner(home)? != daemon
    {
        return Err("Daemon impact changed during review.".into());
    }
    Ok(Review { daemon, sessions })
}

pub(crate) async fn restart(
    binary: &Path,
    source: &SourceConfig,
    approved: &Review,
) -> Result<(), String> {
    if owner(&source.home)? != approved.daemon {
        return Err("Daemon changed before restart.".into());
    }
    let output = command(binary, &source.home)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "Restart failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    for _ in 0..20 {
        if codex_standalone::exited(&approved.daemon)
            && owner(&source.home).is_ok_and(|now| now != approved.daemon)
        {
            return Ok(());
        }
        sleep(Duration::from_millis(100)).await;
    }
    Err("Could not verify replacement of the original daemon.".into())
}
