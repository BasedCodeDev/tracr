//! Forward-only capture of visible Codex turns in initialized worktrees.

use crate::{
    browser::{Browser, Provider, SourceSpec},
    domain::SessionKey,
    inline_terminal::Manager,
    project::{Checkout, PROJECT_DIR, TRANSCRIPTS},
    transcript::{Transcript, VisibleHistoryTurn},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Enrollment {
    pub root: PathBuf,
    pub id: String,
    pub source_commit: Option<String>,
    pub working_directory: PathBuf,
    pub parent_id: Option<String>,
    baseline: BTreeSet<String>,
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
                Some((record.key, enrollment))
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
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.directory.join(format!("{stem}.lock")))
            .map_err(|error| error.to_string())?;
        // SAFETY: the owned descriptor remains open for the lifetime of SessionLock.
        if unsafe { libc::flock(guard.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(SessionLock {
            _guard: guard,
            path: self.directory.join(format!("{stem}.json")),
            key: key.clone(),
        })
    }
}

pub struct SessionLock {
    _guard: File,
    path: PathBuf,
    key: SessionKey,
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
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|error| error.to_string())?;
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
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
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
        .filter(|turn| !enrollment.baseline.contains(&turn.id))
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
    File::open(&directory)
        .and_then(|file| file.sync_all())
        .map_err(|error| error.to_string())
}

#[derive(Clone)]
struct Target {
    observed: PathBuf,
    fresh: bool,
    parent: Option<String>,
}

struct Prepared {
    checkout: Checkout,
    directory: PathBuf,
    record: Record,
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
    let Some(checkout) = Checkout::resolve(&directory).await? else {
        return Ok(None);
    };
    if !checkout.initialized()? {
        return Ok(None);
    }
    let record = store.lock(key)?.snapshot()?;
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
    }))
}

async fn capture(
    store: &Store,
    key: &SessionKey,
    target: &Target,
    prepared: Prepared,
    provider: &Provider,
    baseline_only: bool,
) -> Result<bool, String> {
    // Live terminal and catalog paths can lag a relink. Confirm the current native session
    // before reading history, then recheck the capture revision under the publication lock.
    let Some(native) = provider.read(key).await? else {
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
    if baseline_only && prepared.record.enrollment.is_some() {
        return Ok(true);
    }
    let history = provider.visible_history(key).await?;
    let new_enrollment = if prepared.record.enrollment.is_none() {
        let cwd = prepared
            .directory
            .strip_prefix(&prepared.checkout.root)
            .map_err(|_| "Session working directory is outside its checkout")?;
        Some(Enrollment {
            root: prepared.checkout.root.clone(),
            id: random_id()?,
            source_commit: crate::git::head(&prepared.checkout.root).await?.oid,
            working_directory: cwd.to_owned(),
            parent_id: target.parent.clone(),
            baseline: if target.fresh && prepared.record.revision == 0 {
                BTreeSet::new()
            } else {
                history.iter().map(|turn| turn.id.clone()).collect()
            },
        })
    } else {
        None
    };

    let lock = store.lock(key)?;
    if lock.snapshot()? != prepared.record || !prepared.checkout.initialized()? {
        return Ok(false);
    }
    let enrollment = if let Some(new) = &new_enrollment {
        lock.save(new)?;
        new
    } else {
        prepared
            .record
            .enrollment
            .as_ref()
            .expect("existing enrollment")
    };
    if !baseline_only {
        update_transcript(enrollment, history)?;
    }
    Ok(true)
}

impl Store {
    /// Establish an existing session's boundary before giving the user its resumed prompt.
    pub(crate) async fn prime(&self, key: &SessionKey, observed: PathBuf, source: &SourceSpec) {
        let target = Target {
            observed,
            fresh: false,
            parent: None,
        };
        let Ok(Some(prepared)) = prepare(self, key, &target).await else {
            return;
        };
        if prepared.record.enrollment.is_some() {
            return;
        }
        if let Ok(provider) = source.open().await {
            let _ = capture(self, key, &target, prepared, &provider, true).await;
            provider.close().await;
        }
    }
}

type Outcome = (SessionKey, Result<bool, String>);

/// Schedules provider and filesystem work independently of rendering and input.
pub(crate) struct Capture {
    pub(crate) store: Store,
    pending: BTreeMap<u64, Option<String>>,
    fresh: BTreeMap<SessionKey, Target>,
    recent: BTreeMap<SessionKey, Target>,
    errors: BTreeMap<SessionKey, String>,
    next: Instant,
    next_catch_up: Instant,
    running: Option<tokio::task::JoinHandle<Vec<Outcome>>>,
}

impl Capture {
    pub(crate) fn new(state_dir: &Path) -> Self {
        Self {
            store: Store::new(state_dir),
            pending: BTreeMap::new(),
            fresh: BTreeMap::new(),
            recent: BTreeMap::new(),
            errors: BTreeMap::new(),
            next: Instant::now(),
            next_catch_up: Instant::now(),
            running: None,
        }
    }

    pub(crate) fn mark_new(&mut self, terminal_id: u64) {
        self.pending.entry(terminal_id).or_insert(None);
    }

    pub(crate) fn set_parent(&mut self, terminal_id: u64, parent_id: String) {
        self.pending.insert(terminal_id, Some(parent_id));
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
                    let parent = self.pending.remove(&terminal.id).flatten();
                    self.fresh.insert(
                        key.clone(),
                        Target {
                            observed: terminal.folder.clone(),
                            fresh: true,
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
                    Ok(false) => {}
                    Err(error) => {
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
                Some((
                    session.key,
                    Target {
                        observed,
                        fresh: false,
                        parent: None,
                    },
                ))
            })
            .collect();
        let mut targets = std::mem::replace(&mut self.recent, active.clone());
        targets.extend(active);
        targets.extend(
            self.fresh
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        targets.retain(|key, _| {
            !browser
                .session_record(key)
                .is_some_and(|record| record.archived)
        });
        self.errors.retain(|key, _| targets.contains_key(key));
        let catch_up = Instant::now() >= self.next_catch_up;
        if catch_up {
            self.next_catch_up = Instant::now() + Duration::from_secs(30);
        }
        if catch_up || !targets.is_empty() {
            let specs = browser.specs.clone();
            let store = self.store.clone();
            self.running = Some(tokio::spawn(async move {
                run_batch(store, specs, targets, catch_up).await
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

async fn run_batch(
    store: Store,
    specs: Vec<SourceSpec>,
    targets: BTreeMap<SessionKey, Target>,
    catch_up: bool,
) -> Vec<Outcome> {
    let enrolled = if catch_up {
        store.enrolled()
    } else {
        Vec::new()
    };
    let backlog: Vec<_> = enrolled
        .into_iter()
        .filter(|(key, _)| !targets.contains_key(key))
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
                    None => return Ok(true),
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
                    return Ok(true);
                };
                slot.insert(spec.open().await?);
            }
            let provider = &providers[&key.source_id];
            match (target, prepared, replay) {
                (Some(target), Some(prepared), _) => {
                    capture(&store, &key, &target, prepared, provider, false).await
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
        fresh: false,
        parent: None,
    };
    let Some(prepared) = prepare(store, key, &target).await? else {
        return Ok(false);
    };
    // A cleared or changed enrollment belongs to the relocation flow.
    if prepared.record.enrollment.as_ref() != Some(enrollment) {
        return Ok(false);
    }
    capture(store, key, &target, prepared, provider, false).await
}

#[cfg(test)]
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
            fs::create_dir(&home).unwrap();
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
            }
        }

        fn history(&self, turns: Vec<Value>, native_cwd: &Path) {
            let SourceSpec::Codex { source, .. } = &self.spec else {
                unreachable!()
            };
            fs::write(
                source.home.join("fake.json"),
                json!({"visible_turns": turns, "read_cwd": native_cwd}).to_string(),
            )
            .unwrap();
        }

        fn target(&self, fresh: bool) -> Target {
            Target {
                observed: self.cwd.clone(),
                fresh,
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
    async fn capture_enrollment_starts_after_existing_history_and_retries_without_duplicates() {
        let fixture = Fixture::new().await;
        let old = turn("old", "completed", "Earlier turn");
        fixture.history(vec![old.clone()], &fixture.cwd);
        fixture.poll(false).await;
        assert!(fixture.enrollment().is_none());
        fixture.checkout.create().unwrap();
        fixture.poll(false).await;
        let started = fixture.enrollment().unwrap();
        assert!(!started.path().exists());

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
        assert_eq!(saved, started);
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
    async fn catch_up_recovers_enrolled_turns_without_an_open_session() {
        let fixture = Fixture::new().await;
        fixture.checkout.create().unwrap();
        let earlier = turn("earlier", "completed", "Before enrollment");
        fixture.history(vec![earlier.clone()], &fixture.cwd);
        fixture.poll(false).await;
        let enrollment = fixture.enrollment().unwrap();
        assert!(!enrollment.path().exists());

        fixture.history(
            vec![earlier, turn("later", "completed", "After enrollment")],
            &fixture.cwd,
        );
        for _ in 0..2 {
            let results = run_batch(
                fixture.store.clone(),
                vec![fixture.spec.clone()],
                BTreeMap::new(),
                true,
            )
            .await;
            assert!(matches!(results.as_slice(), [(_, Ok(true))]));
        }
        let transcript =
            Transcript::parse(&fs::read_to_string(enrollment.path()).unwrap()).unwrap();
        assert_eq!(transcript.entries.len(), 1);
        assert_eq!(transcript.entries[0].text, "After enrollment");
    }

    #[tokio::test]
    async fn freshly_launched_session_captures_first_turn_and_continuation_parent() {
        let fixture = Fixture::new().await;
        fixture.checkout.create().unwrap();
        fixture.history(vec![turn("first", "completed", "First turn")], &fixture.cwd);
        assert!(fixture.poll(true).await);
        let saved = fixture.enrollment().unwrap();
        let transcript = Transcript::parse(&fs::read_to_string(saved.path()).unwrap()).unwrap();
        assert_eq!(transcript.entries[0].text, "First turn");
        assert_eq!(transcript.parent_id.as_deref(), Some("parent-transcript"));
    }

    #[tokio::test]
    async fn stale_native_location_or_changed_revision_never_reinstates_removed_capture() {
        let fixture = Fixture::new().await;
        fixture.checkout.create().unwrap();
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
            !capture(&fixture.store, &fixture.key, &target, old, &provider, false)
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
