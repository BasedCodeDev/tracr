//! A review command belongs to the active terminal and this Tracr process.
use crate::{
    config::{PreviewCommand, PreviewOverrides},
    domain::{RuntimeStatus, SessionKey},
    modal,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{Frame, widgets::Paragraph};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{self, Read},
    os::unix::{fs::MetadataExt, net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::oneshot, task::JoinHandle, time::Instant};

const OUTPUT_LIMIT: usize = 64 * 1024;
const STOP_GRACE: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Owner {
    pub id: u64,
    pub key: Option<SessionKey>,
    pub folder: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Approval {
    Shared(PathBuf, Vec<String>),
    Override(PathBuf, Vec<String>),
}

#[derive(PartialEq, Eq)]
struct Location {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl Location {
    fn read(path: PathBuf) -> io::Result<Self> {
        let stat = std::fs::symlink_metadata(&path)?;
        Ok(Self {
            path,
            device: stat.dev(),
            inode: stat.ino(),
        })
    }

    fn still_present(&self) -> bool {
        Self::read(self.path.clone()).is_ok_and(|current| current == *self)
    }
}

struct Recipe {
    locations: [Location; 3],
    command: Vec<String>,
    approval: Approval,
}

impl Recipe {
    fn root(&self) -> &Path {
        &self.locations[0].path
    }

    async fn resolve(folder: &Path, overrides: &PreviewOverrides) -> Result<Self, String> {
        let root = crate::git::checkout_path(folder)
            .await
            .map_err(|error| format!("Cannot resolve the terminal's Git checkout: {error}"))?
            .ok_or("The terminal needs a Git checkout to run a preview.")?;
        let dirs = crate::git::resolve_directory(&root).await?;
        let locations = [root.clone(), root.join(".git"), dirs.git_dir].map(Location::read);
        let [root_location, marker, git_dir] = locations;
        let locations = [
            root_location.map_err(|error| format!("Cannot inspect checkout: {error}"))?,
            marker.map_err(|error| format!("Cannot inspect checkout marker: {error}"))?,
            git_dir.map_err(|error| format!("Cannot inspect Git directory: {error}"))?,
        ];
        let config = root.join(".tracr-preview.toml");
        let (command, approval) = if let Some(entry) = overrides.get(&root) {
            let command = entry.command.clone();
            let approval = Approval::Override(root, command.clone());
            (command, approval)
        } else {
            let content = match std::fs::read_to_string(&config) {
                Ok(content) => content,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err("Add .tracr-preview.toml at the checkout root or a preview_overrides entry in Tracr's config.".into());
                }
                Err(error) => return Err(format!("Cannot read {}: {error}", config.display())),
            };
            let PreviewCommand { command } = toml::from_str(&content)
                .map_err(|error| format!("Invalid {}: {error}", config.display()))?;
            let approval = Approval::Shared(dirs.common_dir, command.clone());
            (command, approval)
        };
        if command
            .first()
            .is_none_or(|program| program.trim().is_empty())
            || command.iter().any(|argument| argument.contains('\0'))
        {
            return Err("Preview command must contain an executable and valid arguments.".into());
        }
        Ok(Self {
            locations,
            command,
            approval,
        })
    }

    fn present(&self) -> bool {
        self.locations.iter().all(Location::still_present)
    }
}

#[derive(Default)]
pub struct Controller {
    overrides: Arc<PreviewOverrides>,
    approved: HashSet<Approval>,
    state: Option<State>,
    errors: HashMap<u64, (Owner, String)>,
    next: Option<Owner>,
}

enum State {
    Resolving(Owner, JoinHandle<Result<Recipe, String>>),
    Confirming(Owner, Confirmation),
    Running {
        owner: Owner,
        root: PathBuf,
        stop: Option<oneshot::Sender<()>>,
        task: JoinHandle<Result<(), String>>,
        status: RuntimeStatus,
        catalog_in_checkout: bool,
    },
}

impl Controller {
    pub fn set_overrides(&mut self, overrides: PreviewOverrides) {
        self.overrides = Arc::new(overrides);
    }

    pub(crate) fn press(&mut self, owner: Owner) {
        match &mut self.state {
            Some(State::Running {
                owner: previous,
                stop,
                ..
            }) => {
                // Closing the sender wakes the worker. It retains the slot through cleanup.
                stop.take();
                if *previous != owner {
                    self.next = Some(owner);
                }
            }
            Some(_) => {}
            None => {
                self.errors.remove(&owner.id);
                let folder = owner.folder.clone();
                let overrides = self.overrides.clone();
                let task = tokio::spawn(async move { Recipe::resolve(&folder, &overrides).await });
                self.state = Some(State::Resolving(owner, task));
            }
        }
    }

    pub(crate) fn needs_poll(&self) -> bool {
        self.state.is_some() || !self.errors.is_empty()
    }

    pub(crate) fn confirmation(&self) -> Option<&Confirmation> {
        match &self.state {
            Some(State::Confirming(_, confirmation)) => Some(confirmation),
            _ => None,
        }
    }

    pub fn label(&self, terminal: u64) -> &'static str {
        match &self.state {
            Some(State::Resolving(owner, _)) if owner.id == terminal => "Preparing preview…",
            Some(State::Running {
                owner,
                stop: Some(_),
                ..
            }) if owner.id == terminal => "F5 Stop preview",
            Some(State::Running { stop: None, .. }) => "Stopping preview…",
            _ => "F5 Preview",
        }
    }

    pub(crate) fn input(&mut self, key: KeyEvent, status: impl FnOnce(&Owner) -> RuntimeStatus) {
        let Some(State::Confirming(_, confirmation)) = &mut self.state else {
            return;
        };
        let Some(launch) = confirmation.key(key) else {
            return;
        };
        let Some(State::Confirming(owner, confirmation)) = self.state.take() else {
            unreachable!("confirmation owns input");
        };
        if launch {
            let runtime = status(&owner);
            self.approved.insert(confirmation.recipe.approval.clone());
            self.launch(owner, confirmation.recipe, runtime);
        }
    }

    fn launch(&mut self, owner: Owner, recipe: Recipe, status: RuntimeStatus) {
        let (stop, stopped) = oneshot::channel();
        let root = recipe.root().to_owned();
        let task = tokio::spawn(run(recipe, stopped));
        self.state = Some(State::Running {
            owner,
            root,
            stop: Some(stop),
            task,
            status,
            catalog_in_checkout: false,
        });
    }

    pub(crate) async fn update(
        &mut self,
        active: Option<&Owner>,
        interactive: bool,
        status_for: impl Fn(&Owner) -> RuntimeStatus,
        catalog_in_checkout: impl Fn(&Owner, &Path) -> Option<bool>,
    ) -> bool {
        match &mut self.state {
            Some(State::Resolving(owner, task)) if active != Some(owner) || !interactive => {
                task.abort();
                self.state = None;
            }
            Some(State::Resolving(_, task)) if task.is_finished() => {
                let Some(State::Resolving(owner, task)) = self.state.take() else {
                    unreachable!("finished resolution must own the task");
                };
                match task.await {
                    Ok(Ok(recipe)) if self.approved.contains(&recipe.approval) => {
                        let status = status_for(&owner);
                        self.launch(owner, recipe, status);
                    }
                    Ok(Ok(recipe)) => {
                        self.state = Some(State::Confirming(owner, Confirmation::new(recipe)))
                    }
                    Ok(Err(error)) => self.record(owner, error),
                    Err(error) => self.record(owner, format!("Preview setup failed: {error}")),
                }
            }
            Some(State::Confirming(owner, _)) if active != Some(owner) || !interactive => {
                self.state = None;
            }
            Some(State::Running { task, .. }) if task.is_finished() => {
                let Some(State::Running { owner, task, .. }) = self.state.take() else {
                    unreachable!("finished command must own the task");
                };
                match task.await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => self.record(owner, error),
                    Err(error) => self.record(owner, format!("Preview task failed: {error}")),
                }
                if let Some(next) = self.next.take()
                    && active == Some(&next)
                    && interactive
                {
                    self.press(next);
                }
            }
            Some(State::Running {
                owner,
                root,
                status,
                stop,
                catalog_in_checkout: previous_catalog_match,
                ..
            }) if stop.is_some() => {
                let next = status_for(owner);
                let resumed = next == RuntimeStatus::Running
                    && matches!(*status, RuntimeStatus::Idle | RuntimeStatus::Waiting { .. });
                *status = next;
                // Inventory can disagree with the resolved terminal directory
                // before launch. Only react to a change away from this checkout.
                let catalog_match = catalog_in_checkout(owner, root);
                let relocated = *previous_catalog_match && catalog_match == Some(false);
                *previous_catalog_match |= catalog_match == Some(true);
                if active == Some(owner) && !resumed && !relocated {
                    return false;
                }
                stop.take();
            }
            _ => return false,
        }
        true
    }

    fn record(&mut self, owner: Owner, error: String) {
        self.errors.insert(owner.id, (owner, error));
    }

    pub(crate) fn take_error(&mut self, active: &Owner) -> Option<String> {
        self.errors
            .remove(&active.id)
            .and_then(|(owner, error)| (&owner == active).then_some(error))
    }

    pub async fn shutdown(&mut self) {
        match self.state.take() {
            Some(State::Resolving(_, task)) => task.abort(),
            Some(State::Running { stop, task, .. }) => {
                drop(stop);
                let _ = task.await;
            }
            _ => {}
        }
    }
}

pub(crate) struct Confirmation {
    recipe: Recipe,
    focus: usize,
    scroll: u16,
    limit: std::cell::Cell<u16>,
}

const BUTTONS: [modal::Button<bool>; 2] = [
    modal::Button {
        action: false,
        label: "Cancel",
        enabled: true,
        primary: false,
    },
    modal::Button {
        action: true,
        label: "Launch",
        enabled: true,
        primary: true,
    },
];

impl Confirmation {
    fn new(recipe: Recipe) -> Self {
        Self {
            recipe,
            focus: 0,
            scroll: 0,
            limit: Default::default(),
        }
    }

    fn key(&mut self, key: KeyEvent) -> Option<bool> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        self.scroll = self.scroll.min(self.limit.get());
        match key.code {
            KeyCode::Esc => return Some(false),
            KeyCode::Tab | KeyCode::BackTab => {
                modal::cycle(&mut self.focus, &[true; 2], key.code == KeyCode::BackTab);
            }
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down => self.scroll = self.scroll.saturating_add(1).min(self.limit.get()),
            _ => return modal::activate(key, &BUTTONS, self.focus),
        }
        None
    }

    pub fn draw(&self, frame: &mut Frame<'_>) {
        let inner = modal::shell(frame, "Launch checkout preview?", 82, 18);
        let regions = modal::regions(inner);
        let scope = match self.recipe.approval {
            Approval::Shared(..) => {
                "Approve this command for this repository's checkouts during this Tracr run."
            }
            Approval::Override(..) => {
                "Approve this override for this checkout during this Tracr run."
            }
        };
        self.limit.set(modal::body(
            frame,
            regions.body,
            format!(
                "Checkout\n{:?}\n\nCommand\n{:?}\n\n{scope}",
                self.recipe.root(),
                self.recipe.command
            ),
            self.scroll,
        ));
        modal::buttons(frame, regions.actions, &BUTTONS, Some(self.focus));
        frame.render_widget(
            Paragraph::new("Tab select · Enter activate · Esc cancel"),
            regions.hints,
        );
    }
}

struct Process(Option<Child>);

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

impl Drop for Process {
    fn drop(&mut self) {
        if self.0.is_some() {
            let _ = self.reap_after_kill();
        }
    }
}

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

async fn run(recipe: Recipe, mut stop: oneshot::Receiver<()>) -> Result<(), String> {
    if !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return Ok(());
    }
    if !recipe.present() {
        return Err("The preview checkout changed before launch.".into());
    }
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
    let child = Command::new(program)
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
    let mut process = Process(Some(child));
    let mut output = VecDeque::with_capacity(OUTPUT_LIMIT);
    let mut check = tokio::time::interval(Duration::from_millis(25));
    let mut scan_checkout = Instant::now();
    let exited = loop {
        tokio::select! {
            biased;
            _ = &mut stop => break false,
            _ = check.tick() => {}
        }
        drain(&mut reader, &mut output)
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
    process.group_signal(libc::SIGTERM);
    process.group_signal(libc::SIGCONT);
    let deadline = Instant::now() + STOP_GRACE;
    while Instant::now() < deadline {
        check.tick().await;
        let _ = drain(&mut reader, &mut output);
    }
    let status = process
        .reap_after_kill()
        .map_err(|error| format!("Could not reap preview: {error}"))?;
    let _ = drain(&mut reader, &mut output);
    if exited && !status.success() {
        let output = String::from_utf8_lossy(output.make_contiguous());
        let output = output
            .lines()
            .map(crate::browser::safe_text)
            .collect::<Vec<_>>()
            .join("\n");
        return Err(format!("Preview exited with {status}.\n\n{output}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(path: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(path)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}: {:?}", args, output);
    }

    #[tokio::test]
    async fn replacement_waits_for_cleanup_and_reuses_shared_approval() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main");
        std::fs::create_dir(&main).unwrap();
        git(&main, &["init", "-q"]);
        std::fs::write(
            main.join(".tracr-preview.toml"),
            "command = [\"/bin/sh\", \"./preview.sh\"]",
        )
        .unwrap();
        std::fs::write(
            main.join("preview.sh"),
            "echo $$ > preview.pid\ntrap '' TERM\nwhile :; do sleep 1; done\n",
        )
        .unwrap();
        git(&main, &["add", "."]);
        git(
            &main,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "-qm",
                "Preview",
            ],
        );
        let linked = temp.path().join("linked");
        git(
            &main,
            &["worktree", "add", "-qb", "review", linked.to_str().unwrap()],
        );

        let owner = |id, folder| Owner {
            id,
            key: None,
            folder,
        };
        let first = owner(1, main.clone());
        let second = owner(2, linked.clone());
        let mut controller = Controller::default();
        let mut ticks = tokio::time::interval(Duration::from_millis(10));

        let recipe = Recipe::resolve(&main, &PreviewOverrides::new())
            .await
            .unwrap();
        let override_recipe = Recipe::resolve(
            &main,
            &PreviewOverrides::from([(
                main.clone(),
                PreviewCommand {
                    command: recipe.command.clone(),
                },
            )]),
        )
        .await
        .unwrap();
        assert_ne!(recipe.approval, override_recipe.approval);
        controller.approved.insert(recipe.approval.clone());
        controller.launch(first, recipe, RuntimeStatus::Idle);
        let pid_file = main.join("preview.pid");
        let pid: u32 = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(contents) = std::fs::read_to_string(&pid_file)
                    && let Ok(pid) = contents.trim().parse()
                {
                    break pid;
                }
                ticks.tick().await;
            }
        })
        .await
        .unwrap();

        controller.press(second.clone());
        let linked_pid = linked.join("preview.pid");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !linked_pid.exists() {
                controller
                    .update(Some(&second), true, |_| RuntimeStatus::Idle, |_, _| None)
                    .await;
                assert!(controller.confirmation().is_none());
                ticks.tick().await;
            }
        })
        .await
        .unwrap();
        assert!(!Path::new("/proc").join(pid.to_string()).exists());
        controller.shutdown().await;
    }
}
