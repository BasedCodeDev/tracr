use crate::domain::LaunchCommand;
use std::{
    io,
    process::ExitStatus,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub async fn run(command: &LaunchCommand, terminate: &AtomicBool) -> io::Result<ExitStatus> {
    if terminate.load(Ordering::Relaxed) {
        return Err(io::Error::from(io::ErrorKind::Interrupted));
    }
    let mut child = tokio::process::Command::new(&command.executable)
        .args(&command.args)
        .envs(command.env.iter().cloned())
        .current_dir(&command.cwd)
        .kill_on_drop(true)
        .spawn()?;
    loop {
        if terminate.load(Ordering::Relaxed) {
            child.start_kill()?;
            return child.wait().await;
        }
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
