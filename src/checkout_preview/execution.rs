use super::settings;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::{net::UnixStream, process::CommandExt};
use std::{
    collections::VecDeque,
    ffi::OsString,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::Duration,
};
#[cfg(unix)]
use std::{process::Child, time::Instant};
use tokio::sync::watch;

pub(crate) type Environment = Vec<(OsString, OsString)>;

const OUTPUT_LIMIT: usize = 64 * 1024;
#[cfg(unix)]
const STOP_GRACE: Duration = Duration::from_secs(1);
const CHECK_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Clone, Debug, Hash, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Location {
    #[serde(with = "unix_path")]
    pub(super) path: PathBuf,
    device: u64,
    inode: u64,
}

impl Location {
    pub(super) fn read(path: PathBuf) -> io::Result<Self> {
        let (device, inode) = crate::platform::path_identity(&path)?;
        Ok(Self {
            path,
            device,
            inode,
        })
    }

    pub(super) fn still_present(&self) -> bool {
        Self::read(self.path.clone()).is_ok_and(|current| current == *self)
    }
}

mod unix_path {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::{
        ffi::OsString,
        path::{Path, PathBuf},
    };

    pub(super) fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
        path.as_os_str().serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PathBuf, D::Error> {
        OsString::deserialize(deserializer).map(PathBuf::from)
    }
}

/// A checked-out directory and the exact arguments approved by the view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExecutionRecipe {
    pub(super) locations: [Location; 3],
    pub(super) command: Vec<String>,
}

impl ExecutionRecipe {
    pub(crate) fn root(&self) -> &Path {
        &self.locations[0].path
    }

    fn present(&self) -> bool {
        self.locations.iter().all(Location::still_present)
    }

    fn validate(&self) -> Result<(), String> {
        settings::validate(&self.command)?;
        if self
            .locations
            .iter()
            .any(|location| !location.path.is_absolute())
            || self.locations[1].path != self.root().join(".git")
        {
            return Err("Invalid preview checkout identity.".into());
        }
        if !self.present() {
            return Err("The preview checkout changed before launch.".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ExecutionStatus {
    Starting,
    Running(u32),
    Stopping,
    Completed,
    Stopped,
    Failed(String),
}

impl ExecutionStatus {
    pub(super) fn is_finished(&self) -> bool {
        matches!(self, Self::Completed | Self::Stopped | Self::Failed(_))
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExecutionSnapshot {
    pub(crate) status: ExecutionStatus,
    pub(crate) output: String,
}

/// Owns one process group. The owner can serve snapshots to successive observers.
/// Dropping the owner requests stop.
pub(crate) struct Execution {
    stop: Option<Sender<()>>,
    status: watch::Receiver<ExecutionStatus>,
    output: Arc<Mutex<VecDeque<u8>>>,
}

impl Execution {
    pub(crate) fn start(recipe: ExecutionRecipe) -> Self {
        Self::start_in_environment(recipe, None)
    }

    pub(crate) fn start_in_environment(
        recipe: ExecutionRecipe,
        environment: Option<Environment>,
    ) -> Self {
        let (stop, stopped) = mpsc::channel();
        let (publish, status) = watch::channel(ExecutionStatus::Starting);
        let output = Arc::new(Mutex::new(VecDeque::with_capacity(OUTPUT_LIMIT)));
        let worker_output = Arc::clone(&output);
        let worker_status = publish.clone();
        // The host dispatches synchronous requests on a current-thread runtime.
        if let Err(error) = thread::Builder::new()
            .name("checkout-preview".into())
            .spawn(move || {
                let status = run(recipe, environment, stopped, &worker_status, &worker_output)
                    .unwrap_or_else(|error| ExecutionStatus::Failed(safe_output(error.as_bytes())));
                worker_status.send_replace(status);
            })
        {
            publish.send_replace(ExecutionStatus::Failed(format!(
                "Could not start preview worker: {error}"
            )));
        }
        Self {
            stop: Some(stop),
            status,
            output,
        }
    }

    pub(crate) fn snapshot(&self) -> ExecutionSnapshot {
        // A terminal status is published after the last drain and the leader was reaped.
        let status = self.status_value();
        let bytes: Vec<_> = self.output.lock().unwrap().iter().copied().collect();
        ExecutionSnapshot {
            status,
            output: safe_output(&bytes),
        }
    }

    pub(super) fn running_pid(&self) -> Option<u32> {
        match self.status_value() {
            ExecutionStatus::Running(pid) if self.can_stop() => Some(pid),
            _ => None,
        }
    }

    pub(crate) fn can_stop(&self) -> bool {
        self.stop.is_some()
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.status.borrow().is_finished() || self.status.has_changed().is_err()
    }

    pub(crate) fn stop(&mut self) {
        drop(self.stop.take());
    }

    pub(crate) async fn wait(&self) -> ExecutionStatus {
        let _ = self
            .status
            .clone()
            .wait_for(ExecutionStatus::is_finished)
            .await;
        self.status_value()
    }

    fn status_value(&self) -> ExecutionStatus {
        let closed = self.status.has_changed().is_err();
        let status = self.status.borrow();
        if closed && !status.is_finished() {
            ExecutionStatus::Failed("Preview worker exited unexpectedly.".into())
        } else {
            status.clone()
        }
    }
}

fn safe_output(bytes: &[u8]) -> String {
    let mut output = String::from_utf8_lossy(bytes)
        .lines()
        .map(crate::browser::safe_text)
        .collect::<Vec<_>>()
        .join("\n");
    let mut start = output.len().saturating_sub(OUTPUT_LIMIT);
    while !output.is_char_boundary(start) {
        start += 1;
    }
    output.drain(..start);
    output
}

#[cfg(unix)]
struct Process(Option<Child>);

#[cfg(unix)]
impl Process {
    fn group_signal(&self, signal: i32) {
        if let Some(child) = &self.0 {
            // The unreaped leader reserves this process-group ID through cleanup.
            unsafe {
                libc::kill(-(child.id() as i32), signal);
            }
        }
    }

    fn exited(&self) -> io::Result<bool> {
        let child = self.0.as_ref().expect("preview leader is still owned");
        // Observe a launcher exit without releasing its PID before signaling workers.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let result = libc::waitid(
                libc::P_PID,
                child.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            );
            if result == -1 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    return Ok(false);
                }
                return Err(error);
            }
            Ok(info.si_pid() != 0)
        }
    }

    fn reap_after_kill(&mut self) -> io::Result<std::process::ExitStatus> {
        self.group_signal(libc::SIGKILL);
        self.0.take().expect("preview leader is still owned").wait()
    }
}

#[cfg(unix)]
impl Drop for Process {
    fn drop(&mut self) {
        if self.0.is_some() {
            let _ = self.reap_after_kill();
        }
    }
}

#[cfg(unix)]
fn drain(reader: &mut UnixStream, output: &mut VecDeque<u8>) -> io::Result<()> {
    let mut buffer = [0; 8192];
    // Keep up with a busy command without starving the stop or exit checks.
    for _ in 0..32 {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                let excess = (output.len() + count).saturating_sub(OUTPUT_LIMIT);
                output.drain(..excess);
                output.extend(&buffer[..count]);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn run(
    recipe: ExecutionRecipe,
    environment: Option<Environment>,
    stop: Receiver<()>,
    status: &watch::Sender<ExecutionStatus>,
    output: &Mutex<VecDeque<u8>>,
) -> Result<ExecutionStatus, String> {
    if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        return Ok(ExecutionStatus::Stopped);
    }
    recipe.validate()?;
    let root = recipe.root();
    let executable = Path::new(&recipe.command[0]);
    let program = if executable.is_relative() && recipe.command[0].contains('/') {
        root.join(executable)
    } else {
        executable.to_owned()
    };
    let (mut reader, writer) = UnixStream::pair().map_err(|error| error.to_string())?;
    reader
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    let stderr = writer.try_clone().map_err(|error| error.to_string())?;
    let mut command = Command::new(program);
    if let Some(environment) = environment {
        command.env_clear().envs(environment);
    }
    let child = command
        .args(&recipe.command[1..])
        .current_dir(root)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::from(std::os::fd::OwnedFd::from(writer)))
        .stderr(Stdio::from(std::os::fd::OwnedFd::from(stderr)))
        .spawn()
        .map_err(|error| {
            format!(
                "Could not launch {:?} in {root:?}: {error}",
                recipe.command[0]
            )
        })?;
    status.send_replace(ExecutionStatus::Running(child.id()));
    let mut process = Process(Some(child));
    let mut check_after = Duration::ZERO;
    let mut scan_checkout = Instant::now();
    let exited = loop {
        if !matches!(
            stop.recv_timeout(check_after),
            Err(RecvTimeoutError::Timeout)
        ) {
            break false;
        }
        check_after = CHECK_INTERVAL;
        drain(&mut reader, &mut output.lock().unwrap())
            .map_err(|error| format!("Could not read preview output: {error}"))?;
        if process
            .exited()
            .map_err(|error| format!("Could not observe preview process: {error}"))?
        {
            break true;
        }
        if Instant::now() >= scan_checkout {
            if !recipe.present() {
                break false;
            }
            scan_checkout = Instant::now() + Duration::from_millis(250);
        }
    };
    status.send_replace(ExecutionStatus::Stopping);
    process.group_signal(libc::SIGTERM);
    process.group_signal(libc::SIGCONT);
    let deadline = Instant::now() + STOP_GRACE;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        thread::sleep(remaining.min(CHECK_INTERVAL));
        let _ = drain(&mut reader, &mut output.lock().unwrap());
    }
    let status = process
        .reap_after_kill()
        .map_err(|error| format!("Could not reap preview: {error}"))?;
    let _ = drain(&mut reader, &mut output.lock().unwrap());
    if exited && !status.success() {
        return Err(format!("Preview exited with {status}."));
    }
    Ok(if exited {
        ExecutionStatus::Completed
    } else {
        ExecutionStatus::Stopped
    })
}

#[cfg(windows)]
fn run(
    recipe: ExecutionRecipe,
    environment: Option<Environment>,
    stop: Receiver<()>,
    status: &watch::Sender<ExecutionStatus>,
    output: &Mutex<VecDeque<u8>>,
) -> Result<ExecutionStatus, String> {
    use std::os::windows::process::CommandExt;
    let error = |e: io::Error| e.to_string();
    if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        return Ok(ExecutionStatus::Stopped);
    }
    recipe.validate()?;
    let root = recipe.root();
    let executable = Path::new(&recipe.command[0]);
    let program = if executable.components().count() > 1 {
        root.join(executable)
    } else {
        executable.to_owned()
    };
    let (mut reader, writer) = os_pipe::pipe().map_err(error)?;
    let mut command = Command::new(program);
    if let Some(environment) = environment {
        command.env_clear().envs(environment);
    }
    let mut child = command
        .args(&recipe.command[1..])
        .current_dir(root)
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(writer.try_clone().map_err(error)?)
        .stderr(writer)
        .spawn()
        .map_err(error)?;
    drop(command);
    let job =
        match crate::platform::ChildJob::new(std::os::windows::io::AsHandle::as_handle(&child)) {
            Ok(job) => job,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.to_string());
            }
        };
    status.send_replace(ExecutionStatus::Running(child.id()));
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut bytes = [0; 8192];
            while let Ok(count) = reader.read(&mut bytes) {
                if count == 0 {
                    break;
                }
                let mut output = output.lock().unwrap();
                let excess = (output.len() + count).saturating_sub(OUTPUT_LIMIT);
                output.drain(..excess);
                output.extend(&bytes[..count]);
            }
        });
        let result = loop {
            match child.try_wait() {
                Ok(Some(exit)) if exit.success() => break Ok(ExecutionStatus::Completed),
                Ok(Some(exit)) => break Err(format!("Preview exited with {exit}.")),
                Err(e) => break Err(e.to_string()),
                Ok(None) => (),
            }
            if !matches!(
                stop.recv_timeout(CHECK_INTERVAL),
                Err(RecvTimeoutError::Timeout)
            ) || !recipe.present()
            {
                status.send_replace(ExecutionStatus::Stopping);
                break Ok(ExecutionStatus::Stopped);
            }
        };
        drop(job);
        let _ = child.wait();
        result
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::checkout_preview::settings::{Scope, test_checkout};
    use std::{ffi::OsString, fs, os::unix::ffi::OsStringExt};

    #[tokio::test]
    async fn successive_observers_read_and_stop_one_execution() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp
            .path()
            .join(OsString::from_vec(b"checkout-\xff".to_vec()));
        let checkout = test_checkout(&root);
        fs::write(
            root.join("preview.sh"),
            r#"trap '' TERM
printf 'first %s\n' "$$"
while [ ! -f continue ]; do sleep .01; done
printf 'second %s\n' "$$" >&2
while :; do sleep 1; done
"#,
        )
        .unwrap();
        let recipe = checkout
            .recipe(Scope::Shared, vec!["/bin/sh".into(), "./preview.sh".into()])
            .into_execution();
        let wire = serde_json::to_vec(&recipe).unwrap();
        let recipe: ExecutionRecipe = serde_json::from_slice(&wire).unwrap();
        assert_eq!(recipe.root(), root);

        let mut execution = Execution::start(recipe);
        let observe = async |execution: &Execution, prefix: &str| {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let snapshot = execution.snapshot();
                    assert!(matches!(
                        snapshot.status,
                        ExecutionStatus::Starting | ExecutionStatus::Running(_)
                    ));
                    if let Some(pid) = snapshot
                        .output
                        .lines()
                        .find_map(|line| line.strip_prefix(prefix))
                    {
                        break pid.parse::<u32>().unwrap();
                    }
                    tokio::time::sleep(CHECK_INTERVAL).await;
                }
            })
            .await
            .unwrap()
        };
        let first = observe(&execution, "first ").await;
        fs::write(root.join("continue"), "").unwrap();
        let second = observe(&execution, "second ").await;
        assert_eq!(first, second);

        execution.stop();
        let finished = tokio::time::timeout(Duration::from_secs(5), execution.wait())
            .await
            .unwrap();
        assert_eq!(finished, ExecutionStatus::Stopped);
        assert!(execution.is_finished());
        assert!(!Path::new("/proc").join(first.to_string()).exists());

        let final_snapshot = execution.snapshot();
        let snapshot: ExecutionSnapshot =
            serde_json::from_slice(&serde_json::to_vec(&final_snapshot).unwrap()).unwrap();
        assert_eq!(snapshot.status, finished);
        assert_eq!(snapshot.output, format!("first {first}\nsecond {first}"));
    }

    #[tokio::test]
    async fn transferred_recipe_rejects_a_replaced_checkout_marker() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let recipe = test_checkout(root)
            .recipe(Scope::Shared, vec!["/bin/true".into()])
            .into_execution();
        let recipe = serde_json::from_slice(&serde_json::to_vec(&recipe).unwrap()).unwrap();

        fs::rename(root.join(".git"), root.join("old-git")).unwrap();
        fs::create_dir(root.join(".git")).unwrap();
        let execution = Execution::start(recipe);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), execution.wait())
                .await
                .unwrap(),
            ExecutionStatus::Failed("The preview checkout changed before launch.".into()),
        );
    }

    #[test]
    fn safe_output_keeps_a_bounded_utf8_tail() {
        let mut captured = vec![0xff; OUTPUT_LIMIT - 20];
        captured.extend_from_slice("\n\x1b\u{202e}tail\r\n".as_bytes());
        let output = safe_output(&captured);
        assert!(output.len() <= OUTPUT_LIMIT);
        assert!(output.ends_with("\n\\u{1b}\\u{202e}tail"));
    }
}
