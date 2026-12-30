//! Forward-only capture of visible Codex turns in initialized worktrees.

use crate::platform::TracrOpenOptions;
use crate::{
    browser::{Browser, Provider, SourceSpec},
    domain::SessionKey,
    inline_terminal::Manager,
    project::{Checkout, MARKER, PROJECT_DIR, TRANSCRIPTS},
    providers::codex_standalone::{RolloutCursor, capture_starts},
    transcript::{Transcript, VisibleHistoryTurn},
};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Enrollment {
    pub root: PathBuf,
    pub id: String,
    pub source_commit: Option<String>,
    pub working_directory: PathBuf,
    pub parent_id: Option<String>,
    #[serde(default)]
    eligible_turns: BTreeSet<String>,
}

impl Enrollment {
    pub fn path(&self) -> PathBuf {
        transcript_dir(&self.root).join(format!("{}.md", self.id))
    }
}

pub fn transcript_dir(root: &Path) -> PathBuf {
    root.join(PROJECT_DIR).join(TRANSCRIPTS)
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Record {
    key: SessionKey,
    revision: u64,
    enrollment: Option<Enrollment>,
}

#[derive(Clone)]
pub struct Store {
    directory: PathBuf,
}

impl Store {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            directory: state_dir.join("transcript-capture"),
        }
    }

    fn stem(key: &SessionKey) -> Result<String, String> {
        let identity = serde_json::to_vec(key).map_err(|error| error.to_string())?;
        let hash = identity
            .into_iter()
            .fold(0x6c62272e07bb014262b821756295c58du128, |hash, byte| {
                (hash ^ u128::from(byte)).wrapping_mul(0x0000000001000000000000000000013b)
            });
        Ok(format!("{hash:032x}"))
    }

    fn enrolled(&self) -> Vec<(SessionKey, Enrollment)> {
        let Ok(files) = fs::read_dir(&self.directory) else {
            return Vec::new();
        };
        files
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let path = entry.path();
                if path.extension().and_then(|value| value.to_str()) != Some("json") {
                    return None;
                }
                let text = read_file(&path).ok().flatten()?;
                let record: Record = serde_json::from_str(&text).ok()?;
                if path.file_stem()?.to_str()? != Self::stem(&record.key).ok()? {
                    return None;
                }
                let enrollment = record.enrollment?;
                validate(&enrollment).ok()?;
                (!enrollment.eligible_turns.is_empty()).then_some((record.key, enrollment))
            })
            .collect()
    }

    pub(crate) fn inspect(&self, key: &SessionKey) -> Result<Option<Enrollment>, String> {
        Ok(read_record(
            &self.directory.join(format!("{}.json", Self::stem(key)?)),
            key,
        )?
        .enrollment)
    }

    pub fn lock(&self, key: &SessionKey) -> Result<SessionLock, String> {
        let stem = Self::stem(key)?;
        fs::create_dir_all(&self.directory).map_err(|error| error.to_string())?;
        let guard = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .private()
            .no_follow()
            .open(self.directory.join(format!("{stem}.lock")))
            .map_err(|error| error.to_string())?;
        // SAFETY: the owned descriptor remains open for the lifetime of SessionLock.
        if fs2::FileExt::try_lock_exclusive(&guard).is_err() {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(SessionLock {
            guard,
            path: self.directory.join(format!("{stem}.json")),
            key: key.clone(),
        })
    }
}

pub struct SessionLock {
    guard: File,
    path: PathBuf,
    key: SessionKey,
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        // A forked child can briefly share this open description before exec.
        // Release the lock explicitly so a completed operation releases capture promptly.
        let _ = fs2::FileExt::unlock(&self.guard);
    }
}

impl SessionLock {
    fn snapshot(&self) -> Result<Record, String> {
        read_record(&self.path, &self.key)
    }

    pub fn read(&self) -> Result<Option<Enrollment>, String> {
        Ok(self.snapshot()?.enrollment)
    }

    pub fn save(&self, value: &Enrollment) -> Result<(), String> {
        validate(value)?;
        self.write(Some(value.clone()))
    }

    pub(crate) fn invalidate(&self) -> Result<(), String> {
        self.write(self.read()?)
    }

    /// Keep a generation after clearing so an already running capture cannot restore this record.
    pub fn clear(&self) -> Result<(), String> {
        self.write(None)
    }

    fn write(&self, enrollment: Option<Enrollment>) -> Result<(), String> {
        let mut record = self.snapshot()?;
        record.revision = record
            .revision
            .checked_add(1)
            .ok_or("Capture revision overflow")?;
        record.enrollment = enrollment;
        crate::relocation::persist(&self.path, &record)
    }
}

fn read_record(path: &Path, key: &SessionKey) -> Result<Record, String> {
    let record = match read_file(path)? {
        Some(text) => serde_json::from_str::<Record>(&text).map_err(|error| error.to_string())?,
        None => Record {
            key: key.clone(),
            revision: 0,
            enrollment: None,
        },
    };
    if record.key != *key {
        return Err("Transcript enrollment does not match the session".into());
    }
    if let Some(enrollment) = &record.enrollment {
        validate(enrollment)?;
    }
    Ok(record)
}

fn validate(enrollment: &Enrollment) -> Result<(), String> {
    if enrollment.root.is_absolute()
        && enrollment.id.len() == 32
        && enrollment.id.bytes().all(|byte| byte.is_ascii_hexdigit())
        && enrollment.working_directory.is_relative()
        && enrollment.working_directory.components().all(|part| {
            matches!(
                part,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        Ok(())
    } else {
        Err("Invalid transcript enrollment path or ID".into())
    }
}

fn random_id() -> Result<String, String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
    Ok(bytes
        .iter()
        .fold(String::with_capacity(32), |mut id, byte| {
            use std::fmt::Write as _;
            write!(id, "{byte:02x}").expect("writing to a string");
            id
        }))
}

/// Read a regular file without following a symlink at its final path component.
pub fn read_file(path: &Path) -> Result<Option<String>, String> {
    let read = || -> io::Result<Option<String>> {
        let mut file = match OpenOptions::new().read(true).no_follow().open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("expected a regular file"));
        }
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        Ok(Some(text))
    };
    read().map_err(|error| format!("{}: {error}", path.display()))
}

pub(crate) fn directory_exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(format!("{} is not a directory", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// Validate the transcript directory without traversing a symlink.
pub fn ensure_transcript_dir(root: &Path) -> Result<PathBuf, String> {
    if !directory_exists(&root.join(PROJECT_DIR))? {
        return Err("Project directory is unavailable".into());
    }
    let directory = transcript_dir(root);
    match fs::create_dir(&directory) {
        Ok(()) => Ok(directory),
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists && directory_exists(&directory)? =>
        {
            Ok(directory)
        }
        Err(error) => Err(format!("{}: {error}", directory.display())),
    }
}

fn update_transcript(
    enrollment: &Enrollment,
    turns: Vec<VisibleHistoryTurn>,
) -> Result<(), String> {
    let mut entries = turns
        .into_iter()
        .filter(|turn| enrollment.eligible_turns.contains(&turn.id))
        .take_while(|turn| turn.settled)
        .flat_map(|turn| turn.entries)
        .peekable();
    if entries.peek().is_none() {
        return Ok(());
    }
    let directory = ensure_transcript_dir(&enrollment.root)?;
    let path = enrollment.path();
    let previous = read_file(&path)?;
    let mut transcript = match &previous {
        Some(text) => {
            let transcript = Transcript::parse(text)?;
            if transcript.id != enrollment.id {
                return Err(format!(
                    "{} belongs to a different transcript",
                    path.display()
                ));
            }
            transcript
        }
        None => Transcript {
            id: enrollment.id.clone(),
            source_commit: enrollment.source_commit.clone(),
            working_directory: enrollment.working_directory.clone(),
            parent_id: enrollment.parent_id.clone(),
            entries: Vec::new(),
        },
    };
    if transcript.extend(entries) == 0 {
        return Ok(());
    }
    let mut temp =
        tempfile::NamedTempFile::new_in(&directory).map_err(|error| error.to_string())?;
    temp.write_all(transcript.render()?.as_bytes())
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|error| error.to_string())?;
    if read_file(&path)? != previous {
        return Err(format!("{} changed during capture", path.display()));
    }
    if previous.is_some() {
        temp.persist(&path)
    } else {
        temp.persist_noclobber(&path)
    }
    .map_err(|error| format!("{}: {}", path.display(), error.error))?;
    crate::platform::sync_directory(&directory).map_err(|error| error.to_string())
}

#[derive(Clone)]
pub(crate) struct Observation {
    began: Instant,
    wall: SystemTime,
    cursor: Arc<Mutex<Option<(u64, RolloutCursor)>>>,
    settled: Arc<Mutex<Option<(u64, Instant)>>>,
}

impl Observation {
    pub(crate) fn now() -> Self {
        Self {
            began: Instant::now(),
            wall: SystemTime::now(),
            cursor: Arc::default(),
            settled: Arc::default(),
        }
    }

    fn span(&self) -> Option<(SystemTime, SystemTime)> {
        let through = SystemTime::now();
        let wall_elapsed = through.duration_since(self.wall).ok()?;
        // Refuse a clock discontinuity rather than comparing event timestamps across it.
        (wall_elapsed.abs_diff(self.began.elapsed()) < Duration::from_millis(10))
            .then_some((self.wall, through))
    }
}

#[derive(PartialEq, Eq)]
struct MarkerStamp {
    identity: [(u64, u64); 3],
    changed: [SystemTime; 3],
}

fn marker_stamp(checkout: &Checkout) -> Result<Option<MarkerStamp>, String> {
    let project = checkout.project_dir();
    let paths = [&checkout.root, &project, &project.join(MARKER)];
    let mut stamp = MarkerStamp {
        identity: [(0, 0); 3],
        changed: [UNIX_EPOCH; 3],
    };
    for (index, path) in paths.into_iter().enumerate() {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        if (index < 2 && !metadata.is_dir()) || (index == 2 && !metadata.is_file()) {
            return Err(format!("{} is not a regular project path", path.display()));
        }
        #[cfg(unix)]
        {
            stamp.identity[index] = (metadata.dev(), metadata.ino());
        }
        #[cfg(windows)]
        {
            let file = crate::platform::open_metadata(path).map_err(|e| e.to_string())?;
            stamp.identity[index] =
                crate::platform::file_identity(&file).map_err(|e| e.to_string())?;
            if index != 0 {
                stamp.changed[index] =
                    crate::platform::windows::change_time(&file).map_err(|e| e.to_string())?;
            }
        }
        #[cfg(unix)]
        if index != 0 {
            let seconds = u64::try_from(metadata.ctime()).map_err(|error| error.to_string())?;
            let nanos = u32::try_from(metadata.ctime_nsec()).map_err(|error| error.to_string())?;
            stamp.changed[index] = UNIX_EPOCH + Duration::new(seconds, nanos);
        }
    }
    Ok(Some(stamp))
}

#[derive(Clone)]
struct Target {
    observed: PathBuf,
    observation: Option<Observation>,
    observed_through: SystemTime,
    parent: Option<String>,
}

struct Prepared {
    checkout: Checkout,
    directory: PathBuf,
    record: Record,
    marker: MarkerStamp,
}

async fn prepare(
    store: &Store,
    key: &SessionKey,
    target: &Target,
) -> Result<Option<Prepared>, String> {
    if !target.observed.is_absolute() || !target.observed.is_dir() {
        return Ok(None);
    }
    let directory = fs::canonicalize(&target.observed).map_err(|error| error.to_string())?;
    // A checkout containing this canonical directory must be an ancestor.
    // Skip Git discovery only on definite absence. Keep malformed project
    // directories and permission errors subject to the normal checks below.
    if directory.ancestors().all(|ancestor| {
        fs::symlink_metadata(ancestor.join(PROJECT_DIR))
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    }) {
        return Ok(None);
    }
    let Some(checkout) = Checkout::resolve(&directory).await? else {
        return Ok(None);
    };
    let Some(marker) = marker_stamp(&checkout)? else {
        return Ok(None);
    };
    if !checkout.initialized()? || marker_stamp(&checkout)?.as_ref() != Some(&marker) {
        return Ok(None);
    }
    let lock = store.lock(key);
    let state = store.directory.parent().expect("capture state directory");
    if crate::folder_move::pending(state)?.is_some_and(|journal| {
        journal
            .plan
            .entries
            .iter()
            .any(|entry| entry.session.key == *key)
    }) {
        // The folder journal must finish ownership changes before capture can resume.
        return Ok(None);
    }
    let record = lock?.snapshot()?;
    if record
        .enrollment
        .as_ref()
        .is_some_and(|value| value.root != checkout.root)
    {
        // Verified relink owns the enrollment until its file operation completes.
        return Ok(None);
    }
    Ok(Some(Prepared {
        checkout,
        directory,
        record,
        marker,
    }))
}

async fn capture(
    store: &Store,
    key: &SessionKey,
    target: &Target,
    prepared: Prepared,
    provider: &Provider,
) -> Result<bool, String> {
    // Live terminal and catalog paths can lag a relink. Confirm the current native session
    // before using evidence from the rollout, then recheck the revision under the lock.
    let native = if target.observation.is_some() {
        provider.capture_session(key).await?
    } else {
        provider.read(key).await?.map(|summary| (summary, None))
    };
    let Some((native, rollout)) = native else {
        return Ok(false);
    };
    if native.key != *key
        || native
            .cwd
            .as_deref()
            .and_then(|path| fs::canonicalize(path).ok())
            .as_ref()
            != Some(&prepared.directory)
    {
        return Ok(false);
    }

    let evidence = target.observation.as_ref().and_then(|observation| {
        let (mut after, through) = observation.span()?;
        let through = through.min(target.observed_through);
        // The checkout inode guards reads against replacement. Its ctime also changes
        // for ordinary source-file creation, so only project paths bound eligibility.
        after = after
            .max(prepared.marker.changed[1])
            .max(prepared.marker.changed[2]);
        let cursor = match *observation.cursor.lock().expect("rollout cursor") {
            Some((revision, cursor)) if revision == prepared.record.revision => Some(cursor),
            Some(_) => return None,
            None => None,
        };
        let (starts, next) =
            capture_starts(rollout.as_deref()?, &key.native_id, after, through, cursor)?;
        Some((starts, next))
    });
    let observation_intact = target.observation.is_none() || evidence.is_some();
    let new = prepared.record.enrollment.is_none();
    let mut enrollment = if let Some(existing) = &prepared.record.enrollment {
        existing.clone()
    } else {
        let cwd = prepared
            .directory
            .strip_prefix(&prepared.checkout.root)
            .map_err(|_| "Session working directory is outside its checkout")?;
        Enrollment {
            root: prepared.checkout.root.clone(),
            id: random_id()?,
            source_commit: crate::git::head(&prepared.checkout.root).await?.oid,
            working_directory: cwd.to_owned(),
            parent_id: target.parent.clone(),
            eligible_turns: BTreeSet::new(),
        }
    };

    let revision = {
        let lock = store.lock(key)?;
        if lock.snapshot()? != prepared.record
            || marker_stamp(&prepared.checkout)?.as_ref() != Some(&prepared.marker)
        {
            return Ok(false);
        }
        let count = enrollment.eligible_turns.len();
        let cursor = evidence.map(|(starts, cursor)| {
            enrollment.eligible_turns.extend(starts);
            cursor
        });
        if new || enrollment.eligible_turns.len() != count {
            lock.save(&enrollment)?;
        }
        let revision = lock.snapshot()?.revision;
        if let (Some(observation), Some(cursor)) = (&target.observation, cursor) {
            *observation.cursor.lock().expect("rollout cursor") = Some((revision, cursor));
        }
        revision
    };
    if enrollment.eligible_turns.is_empty() {
        return Ok(observation_intact);
    }

    // A full history read pages through every turn, including tool output.
    // New eligible starts advance the revision. Keep polling incomplete turns
    // and periodically replay settled history to repair external changes.
    if let Some(observation) = &target.observation
        && observation
            .settled
            .lock()
            .expect("settled history")
            .is_some_and(|(saved, at)| saved == revision && at.elapsed() < Duration::from_secs(30))
        && enrollment.path().is_file()
    {
        return Ok(observation_intact);
    }
    let history = provider.visible_history(key).await?;
    let lock = store.lock(key)?;
    if lock.snapshot()?.revision != revision
        || !prepared.checkout.initialized()?
        || !marker_stamp(&prepared.checkout)?
            .is_some_and(|marker| marker.identity[0] == prepared.marker.identity[0])
    {
        return Ok(false);
    }
    let settled: BTreeSet<_> = history
        .iter()
        .filter(|turn| turn.settled)
        .map(|turn| &turn.id)
        .collect();
    let complete = enrollment
        .eligible_turns
        .iter()
        .all(|id| settled.contains(id));
    update_transcript(&enrollment, history)?;
    if complete && let Some(observation) = &target.observation {
        *observation.settled.lock().expect("settled history") = Some((revision, Instant::now()));
    }
    Ok(observation_intact)
}

type Outcome = (SessionKey, Result<bool, String>);

/// Schedules provider and filesystem work independently of rendering and input.
pub(crate) struct Capture {
    store: Store,
    pending: BTreeMap<u64, (Observation, Option<String>)>,
    observations: BTreeMap<SessionKey, (PathBuf, Observation)>,
    fresh: BTreeMap<SessionKey, Target>,
    recent: BTreeMap<SessionKey, Target>,
    errors: BTreeMap<SessionKey, String>,
    observers: BTreeMap<SessionKey, crate::shared::Channel>,
    replay: Option<crate::shared::Channel>,
    next: Instant,
    next_catch_up: Instant,
    running: Option<tokio::task::JoinHandle<Vec<Outcome>>>,
}

impl Capture {
    pub(crate) fn new(state_dir: &Path) -> Self {
        Self {
            store: Store::new(state_dir),
            pending: BTreeMap::new(),
            observations: BTreeMap::new(),
            fresh: BTreeMap::new(),
            recent: BTreeMap::new(),
            errors: BTreeMap::new(),
            observers: BTreeMap::new(),
            replay: None,
            next: Instant::now(),
            next_catch_up: Instant::now(),
            running: None,
        }
    }

    pub(crate) fn mark_new(
        &mut self,
        terminal_id: u64,
        observation: Observation,
        parent: Option<String>,
    ) {
        self.pending.insert(terminal_id, (observation, parent));
    }

    pub(crate) fn observe(&mut self, key: SessionKey, folder: PathBuf, observation: Observation) {
        self.observations.insert(key, (folder, observation));
    }

    pub(crate) async fn tick(&mut self, browser: &Browser, terminals: &Manager) -> Option<String> {
        if !self.pending.is_empty() {
            let mut present = BTreeSet::new();
            for terminal in terminals.open_terminals() {
                present.insert(terminal.id);
                if self.pending.contains_key(&terminal.id)
                    && let Some(key) = terminals.conversation_key(terminal)
                    && key.provider.0 == "codex"
                    && terminals.hosted_session_id(key) == Some(terminal.id)
                {
                    let (observation, parent) =
                        self.pending.remove(&terminal.id).expect("pending terminal");
                    self.observe(key.clone(), terminal.folder.clone(), observation.clone());
                    self.fresh.insert(
                        key.clone(),
                        Target {
                            observed: terminal.folder.clone(),
                            observation: Some(observation),
                            observed_through: SystemTime::now(),
                            parent,
                        },
                    );
                    self.next = Instant::now();
                }
            }
            self.pending
                .retain(|terminal, _| present.contains(terminal));
        }

        let mut notice = None;
        if self.running.as_ref().is_some_and(|job| job.is_finished())
            && let Some(job) = self.running.take()
            && let Ok(outcomes) = job.await
        {
            for (key, result) in outcomes {
                match result {
                    Ok(true) => {
                        self.fresh.remove(&key);
                        self.errors.remove(&key);
                    }
                    Ok(false) => {
                        self.observations.remove(&key);
                    }
                    Err(error) => {
                        self.observations.remove(&key);
                        if self.errors.get(&key) != Some(&error) {
                            notice = Some(format!("Transcript capture: {error}"));
                            self.errors.insert(key, error);
                        }
                    }
                }
            }
        }
        if self.running.is_some() || Instant::now() < self.next {
            return notice;
        }
        self.next = Instant::now() + Duration::from_secs(2);
        let active: BTreeMap<_, _> = browser
            .open_sessions()
            .into_iter()
            .filter(|(session, _)| !session.archived && session.key.provider.0 == "codex")
            .filter_map(|(session, _)| {
                let observed = session.cwd?;
                let (folder, observation) = self
                    .observations
                    .entry(session.key.clone())
                    .or_insert_with(|| (observed.clone(), Observation::now()));
                if *folder != observed {
                    *folder = observed.clone();
                    *observation = Observation::now();
                }
                Some((
                    session.key,
                    Target {
                        observed,
                        observation: Some(observation.clone()),
                        observed_through: SystemTime::now(),
                        parent: None,
                    },
                ))
            })
            .collect();
        self.observations.retain(|key, (_, observation)| {
            active.contains_key(key)
                || terminals.hosted_session_id(key).is_some()
                || (!self.recent.contains_key(key)
                    && observation.began.elapsed() < Duration::from_secs(5))
        });
        self.fresh.retain(|key, _| {
            active.contains_key(key) || terminals.hosted_session_id(key).is_some()
        });
        let mut targets = std::mem::replace(&mut self.recent, active.clone());
        // Closing a terminal ends observation. Its durable eligibility still supports replay.
        for target in targets.values_mut() {
            target.observation = None;
        }
        for (key, mut target) in active {
            if let Some(fresh) = self.fresh.get(&key) {
                target.parent = fresh.parent.clone();
            }
            targets.insert(key, target);
        }
        for (key, target) in &self.fresh {
            targets.entry(key.clone()).or_insert_with(|| Target {
                observed: target.observed.clone(),
                parent: target.parent.clone(),
                observation: self
                    .observations
                    .get(key)
                    .map(|(_, observation)| observation.clone()),
                observed_through: SystemTime::now(),
            });
        }
        targets.retain(|key, _| {
            // An unsaved daemon thread has no rollout for the independent history reader.
            // Keep its observation open until discovery sees the first persisted record.
            !browser.is_unsaved_live_session(key)
                && browser
                    .session_record(key)
                    .is_some_and(|record| !record.archived)
        });
        self.errors.retain(|key, _| targets.contains_key(key));
        // Every window retains its own observation boundary for takeover.
        // Only one reads history for each active enrollment. A launching window
        // also has unique parent/first-turn evidence and must deliver it.
        use crate::shared::{Channel, Role};
        self.observers.retain(|key, _| targets.contains_key(key));
        let mut skipped = BTreeSet::new();
        targets.retain(|key, _| {
            let channel = self
                .observers
                .entry(key.clone())
                .or_insert_with(|| Channel::new("capture", (&self.store.directory, key)));
            match channel.poll::<()>(Duration::from_secs(30)) {
                Role::Owner | Role::Local => {
                    channel.publish(());
                    true
                }
                _ if self.fresh.contains_key(key) => true,
                _ => {
                    skipped.insert(key.clone());
                    false
                }
            }
        });
        let mut catch_up = Instant::now() >= self.next_catch_up;
        if catch_up {
            self.next_catch_up = Instant::now() + Duration::from_secs(30);
            let replay = self.replay.get_or_insert_with(|| {
                let sources: Vec<_> = browser
                    .specs
                    .iter()
                    .filter_map(|spec| match spec {
                        SourceSpec::Codex { binary, source } => {
                            Some((binary, &source.home, &source.id))
                        }
                        _ => None,
                    })
                    .collect();
                Channel::new("replay", (&self.store.directory, sources))
            });
            catch_up = matches!(
                replay.poll::<()>(Duration::from_secs(90)),
                Role::Owner | Role::Local
            );
            if catch_up {
                replay.publish(());
            }
        }
        if catch_up || !targets.is_empty() {
            let specs = browser.specs.clone();
            let store = self.store.clone();
            self.running = Some(tokio::spawn(async move {
                run_owned_batch(store, specs, targets, catch_up, skipped).await
            }));
        }
        notice
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(task) = &self.running {
            task.abort();
        }
    }
}

#[cfg(test)]
async fn run_batch(
    store: Store,
    specs: Vec<SourceSpec>,
    targets: BTreeMap<SessionKey, Target>,
    catch_up: bool,
) -> Vec<Outcome> {
    run_owned_batch(store, specs, targets, catch_up, BTreeSet::new()).await
}

async fn run_owned_batch(
    store: Store,
    specs: Vec<SourceSpec>,
    targets: BTreeMap<SessionKey, Target>,
    catch_up: bool,
    skipped: BTreeSet<SessionKey>,
) -> Vec<Outcome> {
    let enrolled = if catch_up {
        store.enrolled()
    } else {
        Vec::new()
    };
    let backlog: Vec<_> = enrolled
        .into_iter()
        .filter(|(key, _)| !targets.contains_key(key) && !skipped.contains(key))
        .map(|(key, enrollment)| (key, None, Some(enrollment)))
        .collect();
    let active = targets
        .into_iter()
        .map(|(key, target)| (key, Some(target), None));
    let mut providers = BTreeMap::new();
    let mut outcomes = Vec::new();
    for (key, target, replay) in active.chain(backlog) {
        let result = async {
            let prepared = if let Some(target) = &target {
                match prepare(&store, &key, target).await? {
                    Some(prepared) => Some(prepared),
                    None => return Ok(false),
                }
            } else {
                None
            };
            if let std::collections::btree_map::Entry::Vacant(slot) =
                providers.entry(key.source_id.clone())
            {
                let Some(spec) = specs
                    .iter()
                    .find(|spec| spec.creation_source_id() == Some(&key.source_id))
                else {
                    return Ok(false);
                };
                slot.insert(spec.open().await?);
            }
            let provider = &providers[&key.source_id];
            match (target, prepared, replay) {
                (Some(target), Some(prepared), _) => {
                    capture(&store, &key, &target, prepared, provider).await
                }
                (_, _, Some(enrollment)) => {
                    replay_enrollment(&store, &key, &enrollment, provider).await
                }
                _ => Ok(false),
            }
        }
        .await;
        outcomes.push((key, result));
    }
    for provider in providers.values() {
        provider.close().await;
    }
    outcomes
}

async fn replay_enrollment(
    store: &Store,
    key: &SessionKey,
    enrollment: &Enrollment,
    provider: &Provider,
) -> Result<bool, String> {
    let Some(native) = provider.read(key).await? else {
        return Ok(false);
    };
    let Some(observed) = native.cwd else {
        return Ok(false);
    };
    let target = Target {
        observed,
        observation: None,
        observed_through: SystemTime::now(),
        parent: None,
    };
    let Some(prepared) = prepare(store, key, &target).await? else {
        return Ok(false);
    };
    // A cleared or changed enrollment belongs to the relocation flow.
    if prepared.record.enrollment.as_ref() != Some(enrollment) {
        return Ok(false);
    }
    capture(store, key, &target, prepared, provider).await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        config::SourceConfig,
        domain::{ProviderId, SourceId},
        project::tests::git_fixture,
    };
    use serde_json::{Value, json};
    use std::process::Command;

    struct Fixture {
        _scratch: tempfile::TempDir,
        cwd: PathBuf,
        checkout: Checkout,
        store: Store,
        key: SessionKey,
        spec: SourceSpec,
        rollout: PathBuf,
        observation: Observation,
    }

    impl Fixture {
        async fn new() -> Self {
            let scratch = tempfile::tempdir().unwrap();
            let root = scratch.path().join("checkout");
            let cwd = root.join("inside");
            fs::create_dir_all(&cwd).unwrap();
            git_fixture(&root, &["init"]);
            git_fixture(
                &root,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.test",
                    "commit",
                    "--allow-empty",
                    "-m",
                    "Capture fixture",
                ],
            );
            let checkout = Checkout::resolve(&cwd).await.unwrap().unwrap();
            let home = scratch.path().join("codex");
            fs::create_dir_all(home.join("sessions")).unwrap();
            let store = Store::new(&scratch.path().join("state"));
            let source = SourceConfig {
                id: SourceId("capture-test".into()),
                home,
            };
            let key = SessionKey {
                provider: ProviderId("codex".into()),
                source_id: source.id.clone(),
                native_id: "transcript-session".into(),
            };
            let rollout = source
                .home
                .join("sessions/rollout-fixture-transcript-session.jsonl");
            fs::write(
                &rollout,
                format!(
                    "{}\n",
                    json!({
                        "type": "session_meta", "payload": {"id": key.native_id}
                    })
                ),
            )
            .unwrap();
            let spec = SourceSpec::Codex {
                binary: Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/app-server/fake.py"),
                source,
            };
            Self {
                _scratch: scratch,
                cwd,
                checkout,
                store,
                key,
                spec,
                rollout,
                observation: Observation::now(),
            }
        }

        async fn start(&self, id: &str) {
            // The fixture publishes a start after the full reported second is eligible.
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            tokio::time::sleep(
                // ext4 can round a subsequent marker ctime down to the last kernel tick.
                // Place the fixture event well inside its second before creating the marker.
                Duration::from_millis(1050) - now.subsec_nanos() * Duration::from_nanos(1),
            )
            .await;
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            self.start_written_at(id, now.as_secs(), now);
        }

        fn start_written_at(&self, id: &str, started_at: u64, written_at: Duration) {
            let seconds = written_at.as_secs().try_into().unwrap();
            // SAFETY: gmtime_r writes to a valid tm and seconds points to an initialized time_t.
            let utc = unsafe {
                let mut utc: libc::tm = std::mem::zeroed();
                assert!(!libc::gmtime_r(&seconds, &mut utc).is_null());
                utc
            };
            let timestamp = format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
                utc.tm_year + 1900,
                utc.tm_mon + 1,
                utc.tm_mday,
                utc.tm_hour,
                utc.tm_min,
                utc.tm_sec,
                written_at.subsec_millis()
            );
            self.event(&json!({
                "timestamp": timestamp, "type":"event_msg",
                "payload":{"type":"task_started", "turn_id":id, "started_at":started_at}
            }));
        }

        fn event(&self, event: &Value) {
            writeln!(
                OpenOptions::new().append(true).open(&self.rollout).unwrap(),
                "{event}"
            )
            .unwrap();
        }

        fn history(&self, turns: Vec<Value>, native_cwd: &Path) {
            let SourceSpec::Codex { source, .. } = &self.spec else {
                unreachable!()
            };
            fs::write(
                source.home.join("fake.json"),
                json!({"visible_turns": turns, "read_cwd": native_cwd, "read_path": self.rollout})
                    .to_string(),
            )
            .unwrap();
        }

        fn target(&self, fresh: bool) -> Target {
            Target {
                observed: self.cwd.clone(),
                observation: Some(self.observation.clone()),
                observed_through: SystemTime::now(),
                parent: fresh.then(|| "parent-transcript".into()),
            }
        }

        async fn poll(&self, fresh: bool) -> bool {
            let outcomes = run_batch(
                self.store.clone(),
                vec![self.spec.clone()],
                [(self.key.clone(), self.target(fresh))].into(),
                false,
            )
            .await;
            outcomes.into_iter().next().unwrap().1.unwrap()
        }

        async fn replay(&self) {
            let results = run_batch(
                self.store.clone(),
                vec![self.spec.clone()],
                BTreeMap::new(),
                true,
            )
            .await;
            assert!(matches!(results.as_slice(), [(_, Ok(true))]));
        }

        fn enrollment(&self) -> Option<Enrollment> {
            self.store.lock(&self.key).unwrap().read().unwrap()
        }

        fn git(&self, args: &[&str]) -> String {
            let output = Command::new("git")
                .arg("-C")
                .arg(&self.checkout.root)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success());
            String::from_utf8(output.stdout).unwrap()
        }
    }

    fn turn(id: &str, status: &str, body: &str) -> Value {
        json!({
            "id": id,
            "status": status,
            "items": [{ "id": "reply", "type": "agentMessage", "text": body }]
        })
    }

    #[tokio::test]
    async fn whole_checkout_move_keeps_transcript_and_resumes_capture() {
        use crate::folder_move::{self, Outcome, Source};

        let mut fixture = Fixture::new().await;
        fixture.checkout.create().unwrap();
        fixture.start("original").await;
        let original = turn("original", "completed", "Before checkout move");
        fixture.history(vec![original.clone()], &fixture.cwd);
        assert!(fixture.poll(true).await);
        let mut enrollment = fixture.enrollment().unwrap();
        let original_file = fs::read_to_string(enrollment.path()).unwrap();

        let SourceSpec::Codex { source, .. } = &fixture.spec else {
            unreachable!();
        };
        let native = source.home.join("native.json");
        let mut native_state = json!({"cwd": fixture.cwd, "archived": false, "profile": ":workspace", "reject_update": true, "session_id":fixture.key.native_id});
        fs::write(&native, native_state.to_string()).unwrap();
        let sources = vec![Source {
            binary: Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/app-server/relink_fake.py"),
            home: source.home.clone(),
            id: source.id.clone(),
        }];
        let state = fixture._scratch.path().join("state");
        let target = fixture._scratch.path().join("new-checkout");
        let plan = folder_move::preview(
            sources.clone(),
            fixture.checkout.root.clone(),
            target.clone(),
            &state,
        )
        .await
        .unwrap();
        assert!(
            plan.entries[0]
                .session
                .transcript
                .as_ref()
                .unwrap()
                .description()
                .contains("Carry the transcript with its checkout")
        );
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let result =
            folder_move::execute(plan, state.clone(), sources.clone(), false, tx.clone()).await;
        assert!(
            matches!(result, Outcome::Failed { recovery: true, .. }),
            "{result:?}"
        );
        let old_path = enrollment.path();
        let moved_path = target.join(old_path.strip_prefix(&enrollment.root).unwrap());
        assert_eq!(fs::read_to_string(&moved_path).unwrap(), original_file);
        assert!(!old_path.exists());
        assert_eq!(fixture.enrollment().unwrap(), enrollment);

        native_state["reject_update"] = false.into();
        fs::write(&native, native_state.to_string()).unwrap();
        let saved = folder_move::pending(&state).unwrap().unwrap();
        let result =
            folder_move::execute(saved.plan, state.clone(), sources.clone(), true, tx.clone())
                .await;
        assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
        enrollment.root = target.clone();
        let moved = fixture.enrollment().unwrap();
        assert_eq!(moved, enrollment);
        assert_eq!(fs::read_to_string(moved.path()).unwrap(), original_file);
        assert_eq!(fs::read_dir(transcript_dir(&target)).unwrap().count(), 1);

        // Losing the final acknowledgement must neither duplicate the file nor
        // allow capture to change ownership while the journal still needs recovery.
        let path = state.join("folder-moves/current.json");
        let mut journal: folder_move::Journal =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        journal.phase = "relocating-transcripts".into();
        fs::write(path, serde_json::to_vec(&journal).unwrap()).unwrap();
        fixture.cwd = target.join("inside");
        fixture.checkout = Checkout::resolve(&fixture.cwd).await.unwrap().unwrap();
        assert!(
            prepare(&fixture.store, &fixture.key, &fixture.target(false))
                .await
                .unwrap()
                .is_none()
        );
        let result = folder_move::execute(journal.plan, state, sources, true, tx).await;
        assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
        assert_eq!(fs::read_to_string(moved.path()).unwrap(), original_file);
        fixture.observation = Observation::now();
        fixture.start("continued").await;
        fixture.history(
            vec![
                original,
                turn("continued", "completed", "After checkout move"),
            ],
            &fixture.cwd,
        );
        assert!(fixture.poll(false).await);
        let transcript = Transcript::parse(&fs::read_to_string(moved.path()).unwrap()).unwrap();
        assert_eq!(transcript.id, enrollment.id);
        assert_eq!(transcript.parent_id, enrollment.parent_id);
        assert_eq!(transcript.entries.len(), 2);
        assert_eq!(transcript.entries[1].text, "After checkout move");
    }

    #[tokio::test]
    async fn capture_enrollment_starts_after_existing_history_and_retries_without_duplicates() {
        let fixture = Fixture::new().await;
        let old = turn("old", "completed", "Earlier turn");
        fixture.start("old").await;
        fixture.history(vec![old.clone()], &fixture.cwd);
        fixture.poll(false).await;
        assert!(fixture.enrollment().is_none());
        fixture.checkout.create().unwrap();
        fixture.poll(false).await;
        let started = fixture.enrollment().unwrap();
        assert!(!started.path().exists());

        fixture.start("new").await;
        fixture.history(
            vec![old.clone(), turn("new", "inProgress", "Draft")],
            &fixture.cwd,
        );
        fixture.poll(false).await;
        assert!(!started.path().exists());

        fixture.history(
            vec![old, turn("new", "completed", " Final body\n")],
            &fixture.cwd,
        );
        fixture.poll(false).await;
        fixture.poll(false).await;
        let saved = fixture.enrollment().unwrap();
        assert_eq!(saved.id, started.id);
        assert_eq!(saved.eligible_turns, ["new".to_owned()].into());
        let transcript = Transcript::parse(&fs::read_to_string(saved.path()).unwrap()).unwrap();
        assert_eq!(transcript.entries.len(), 1);
        assert_eq!(transcript.entries[0].text, " Final body\n");
        assert_eq!(transcript.working_directory, Path::new("inside"));
        assert_eq!(
            transcript.source_commit.as_deref(),
            Some(fixture.git(&["rev-parse", "HEAD"]).trim())
        );
        assert!(fixture.git(&["diff", "--cached", "--name-only"]).is_empty());
        assert!(
            fixture
                .git(&["status", "--porcelain", "--untracked-files=all"])
                .contains(".aiproj/transcripts/")
        );
    }

    #[tokio::test]
    async fn settled_capture_skips_repeat_history_until_another_turn_starts() {
        let fixture = Fixture::new().await;
        fixture.checkout.create().unwrap();
        let SourceSpec::Codex { source, .. } = &fixture.spec else {
            unreachable!()
        };
        let reads = || {
            fs::read_to_string(source.home.join("requests.jsonl"))
                .unwrap()
                .matches("thread/turns/list")
                .count()
        };
        fixture.start("first").await;
        let first = turn("first", "completed", "One");
        fixture.history(vec![first.clone()], &fixture.cwd);
        fixture.poll(false).await;
        let initial = reads();
        assert!(initial > 0);
        fixture.poll(false).await;
        assert_eq!(reads(), initial);
        fixture.start("second").await;
        fixture.history(
            vec![first, turn("second", "completed", "Two")],
            &fixture.cwd,
        );
        fixture.poll(false).await;
        assert!(reads() > initial);
        let text = fs::read_to_string(fixture.enrollment().unwrap().path()).unwrap();
        assert_eq!(Transcript::parse(&text).unwrap().entries.len(), 2);
    }

    #[tokio::test]
    async fn catch_up_recovers_only_verified_starts_after_closure_and_restart() {
        let mut fixture = Fixture::new().await;
        fixture.start("earlier").await;
        fixture.checkout.create().unwrap();
        let earlier = turn("earlier", "completed", "Before enrollment");
        fixture.history(vec![earlier.clone()], &fixture.cwd);
        fixture.poll(false).await;
        fixture.start("verified").await;
        fixture.history(
            vec![earlier.clone(), turn("verified", "inProgress", "Draft")],
            &fixture.cwd,
        );
        fixture.poll(false).await;

        let enrollment = fixture.enrollment().unwrap();
        assert_eq!(enrollment.eligible_turns, ["verified".to_owned()].into());
        assert!(!enrollment.path().exists());
        let marker = fixture.checkout.project_dir().join(MARKER);
        fs::remove_file(&marker).unwrap();
        fixture.start("disabled").await;
        let disabled = turn("disabled", "completed", "During the disabled interval");
        let verified = turn("verified", "completed", "Verified before closure");
        fixture.history(
            vec![earlier.clone(), verified.clone(), disabled.clone()],
            &fixture.cwd,
        );
        assert!(!fixture.poll(false).await);
        assert!(!enrollment.path().exists());

        fixture.checkout.create().unwrap();
        fixture.start("gap").await;
        let gap = turn("gap", "completed", "During an observation gap");
        fixture.history(
            vec![
                earlier.clone(),
                verified.clone(),
                disabled.clone(),
                gap.clone(),
            ],
            &fixture.cwd,
        );
        fixture.store = Store::new(&fixture._scratch.path().join("state"));
        fixture.observation = Observation::now();
        fixture.replay().await;
        fixture.replay().await;
        let transcript =
            Transcript::parse(&fs::read_to_string(enrollment.path()).unwrap()).unwrap();
        assert_eq!(
            transcript
                .entries
                .iter()
                .map(|entry| entry.text.as_str())
                .collect::<Vec<_>>(),
            ["Verified before closure"]
        );

        fixture.start("later").await;
        fixture.history(
            vec![
                earlier,
                verified,
                disabled,
                gap,
                turn("later", "completed", "After restart"),
            ],
            &fixture.cwd,
        );
        fixture.poll(false).await;
        fixture.replay().await;
        let transcript =
            Transcript::parse(&fs::read_to_string(enrollment.path()).unwrap()).unwrap();
        assert_eq!(
            transcript
                .entries
                .iter()
                .map(|entry| entry.text.as_str())
                .collect::<Vec<_>>(),
            ["Verified before closure", "After restart"]
        );
        assert!(fixture.git(&["diff", "--cached", "--name-only"]).is_empty());
    }

    #[tokio::test]
    async fn marker_replacement_between_polls_does_not_authorize_disabled_turns() {
        let fixture = Fixture::new().await;
        fixture.checkout.create().unwrap();
        fixture.history(Vec::new(), &fixture.cwd);
        assert!(fixture.poll(false).await);
        let marker = fixture.checkout.project_dir().join(MARKER);
        let saved_marker = marker.with_file_name("marker-disabled");
        fs::rename(&marker, &saved_marker).unwrap();
        fixture.start("disabled").await;
        tokio::time::sleep(Duration::from_millis(3)).await;
        fs::rename(saved_marker, &marker).unwrap();
        let marker_second = u64::try_from(fs::metadata(&marker).unwrap().ctime()).unwrap();
        fixture.start_written_at(
            "delayed",
            marker_second,
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap(),
        );
        fixture.start("enabled").await;
        fs::write(fixture.checkout.root.join("new-code.txt"), "new code").unwrap();
        fixture.history(
            vec![
                turn("disabled", "completed", "Never captured"),
                turn(
                    "delayed",
                    "completed",
                    "Start second overlaps marker restoration",
                ),
                turn("enabled", "completed", "Captured after restoration"),
            ],
            &fixture.cwd,
        );
        assert!(fixture.poll(false).await);
        let saved = fixture.enrollment().unwrap();
        assert_eq!(saved.eligible_turns, ["enabled".to_owned()].into());
        let transcript = Transcript::parse(&fs::read_to_string(saved.path()).unwrap()).unwrap();
        assert_eq!(transcript.entries[0].text, "Captured after restoration");
    }

    #[tokio::test]
    async fn freshly_launched_session_captures_first_turn_and_continuation_parent() {
        let fixture = Fixture::new().await;
        fixture.checkout.create().unwrap();
        fixture.start("first").await;
        fixture.event(
            &json!({"type":"response_item", "payload":{"text":"x".repeat(2 * 1024 * 1024)}}),
        );
        fixture.history(vec![turn("first", "completed", "First turn")], &fixture.cwd);
        assert!(fixture.poll(true).await);
        let saved = fixture.enrollment().unwrap();
        let transcript = Transcript::parse(&fs::read_to_string(saved.path()).unwrap()).unwrap();
        assert_eq!(transcript.entries[0].text, "First turn");
        assert_eq!(transcript.parent_id.as_deref(), Some("parent-transcript"));
    }

    #[tokio::test]
    async fn foreign_and_replaced_rollouts_cannot_authorize_transcript_turns() {
        let fixture = Fixture::new().await;
        fixture.checkout.create().unwrap();
        fixture.history(Vec::new(), &fixture.cwd);
        assert!(fixture.poll(false).await);
        fixture.start("unverified").await;
        let foreign = fixture._scratch.path().join("rollout-foreign.jsonl");
        fs::copy(&fixture.rollout, &foreign).unwrap();
        let SourceSpec::Codex { source, .. } = &fixture.spec else {
            unreachable!()
        };
        let mock = source.home.join("fake.json");
        let mut settings: Value =
            serde_json::from_str(&fs::read_to_string(&mock).unwrap()).unwrap();
        settings["read_path"] = json!(foreign);
        fs::write(&mock, settings.to_string()).unwrap();
        let provider = fixture.spec.open().await.unwrap();
        assert!(matches!(
            provider.capture_session(&fixture.key).await,
            Ok(Some((_, None)))
        ));
        provider.close().await;

        fs::rename(foreign, &fixture.rollout).unwrap();
        fixture.history(
            vec![turn("unverified", "completed", "Unverified")],
            &fixture.cwd,
        );
        assert!(!fixture.poll(false).await);
        let enrollment = fixture.enrollment().unwrap();
        assert!(enrollment.eligible_turns.is_empty());
        assert!(!enrollment.path().exists());
    }

    #[tokio::test]
    async fn in_flight_batch_cannot_authorize_a_start_after_its_active_snapshot() {
        let fixture = Fixture::new().await;
        fixture.checkout.create().unwrap();
        fixture.history(Vec::new(), &fixture.cwd);
        let target = fixture.target(false);
        let prepared = prepare(&fixture.store, &fixture.key, &target)
            .await
            .unwrap()
            .unwrap();
        fixture.start("after").await;
        fixture.history(
            vec![turn("after", "completed", "After last active snapshot")],
            &fixture.cwd,
        );
        let provider = fixture.spec.open().await.unwrap();
        assert!(
            capture(&fixture.store, &fixture.key, &target, prepared, &provider)
                .await
                .unwrap()
        );
        provider.close().await;
        let enrollment = fixture.enrollment().unwrap();
        assert!(enrollment.eligible_turns.is_empty());
        assert!(!enrollment.path().exists());

        // A subsequent active snapshot can see the start. Closed-session replay cannot.
        assert!(fixture.poll(false).await);
        assert!(enrollment.path().exists());
    }

    #[test]
    fn old_enrollment_baselines_grant_no_eligibility() {
        let stored = json!({
            "root": "/owned",
            "id": "0123456789abcdef0123456789abcdef",
            "source_commit": null,
            "working_directory": "inside",
            "parent_id": "parent",
            "baseline": ["old"]
        });
        let enrollment: Enrollment = serde_json::from_value(stored).unwrap();
        assert_eq!(enrollment.id, "0123456789abcdef0123456789abcdef");
        assert_eq!(enrollment.parent_id.as_deref(), Some("parent"));
        assert!(enrollment.eligible_turns.is_empty());
    }

    #[tokio::test]
    async fn stale_native_location_or_changed_revision_never_reinstates_removed_capture() {
        let fixture = Fixture::new().await;
        fixture.checkout.create().unwrap();
        fixture.start("first").await;
        fixture.history(vec![turn("first", "completed", "First turn")], &fixture.cwd);
        fixture.poll(true).await;
        let target = fixture.target(false);
        let old = prepare(&fixture.store, &fixture.key, &target)
            .await
            .unwrap()
            .unwrap();
        let path = fixture.enrollment().unwrap().path();
        {
            let lock = fixture.store.lock(&fixture.key).unwrap();
            assert!(fixture.store.lock(&fixture.key).is_err());
            lock.clear().unwrap();
            fs::remove_file(&path).unwrap();
        }
        let provider = fixture.spec.open().await.unwrap();
        assert!(
            !capture(&fixture.store, &fixture.key, &target, old, &provider)
                .await
                .unwrap()
        );
        provider.close().await;
        assert!(fixture.enrollment().is_none());
        assert!(!path.exists());

        fixture.history(vec![], &fixture.checkout.root);
        assert!(!fixture.poll(false).await);
        assert!(fixture.enrollment().is_none());
    }
}
