//! Cooperative, process-local observers. One window holds the advisory lock for
//! a specific input set. Other windows consume atomic, short-lived snapshots.
//! No terminal protocol change or persistent daemon is required.
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::hash_map::DefaultHasher,
    fs::{File, OpenOptions},
    hash::{Hash, Hasher},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const LIMIT: u64 = 8 * 1024 * 1024;

pub(crate) enum Role<T> {
    Owner,
    Snapshot(T),
    Waiting,
    Local,
}

#[derive(Default)]
pub(crate) struct Channel {
    inner: Option<Files>,
}

struct Files {
    lock: File,
    path: PathBuf,
    key: String,
    owner: bool,
    since: Instant,
}

impl Drop for Files {
    fn drop(&mut self) {
        if self.owner {
            let _ = std::fs::remove_file(&self.path);
            let _ = fs2::FileExt::unlock(&self.lock);
        }
    }
}

impl Channel {
    pub(crate) fn new(kind: &str, key: impl Serialize) -> Self {
        let Some(dir) = runtime() else {
            return Self::default();
        };
        Self::at(&dir, kind, key).unwrap_or_default()
    }

    pub(crate) fn at(dir: &Path, kind: &str, key: impl Serialize) -> io::Result<Self> {
        let key = serde_json::to_string(&key)?;
        let mut hash = DefaultHasher::new();
        key.hash(&mut hash);
        let path = dir.join(format!("shared-v1-{kind}-{:016x}", hash.finish()));
        let mut opts = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let lock = opts
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))?;
        Ok(Self {
            inner: Some(Files {
                lock,
                path,
                key,
                owner: false,
                since: Instant::now(),
            }),
        })
    }

    pub(crate) fn poll<T: DeserializeOwned>(&mut self, ttl: Duration) -> Role<T> {
        let Some(files) = &mut self.inner else {
            return Role::Local;
        };
        if files.owner {
            return Role::Owner;
        }
        match fs2::FileExt::try_lock_exclusive(&files.lock) {
            Ok(()) => {
                files.owner = true;
                let _ = std::fs::remove_file(&files.path);
                return Role::Owner;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => return Role::Local,
        }
        match files.read(ttl) {
            Ok(value) => Role::Snapshot(value),
            Err(e) if e.kind() == io::ErrorKind::NotFound && files.since.elapsed() < ttl => {
                Role::Waiting
            }
            Err(_) => Role::Local,
        }
    }

    pub(crate) fn owner(&self) -> bool {
        self.inner.as_ref().is_some_and(|f| f.owner)
    }

    pub(crate) fn request_refresh(&self) {
        if let Some(files) = &self.inner {
            let _ = File::create_new(files.path.with_extension("refresh"));
        }
    }

    pub(crate) fn take_refresh(&self) -> bool {
        self.inner.as_ref().is_some_and(|files| {
            files.owner && std::fs::remove_file(files.path.with_extension("refresh")).is_ok()
        })
    }

    pub(crate) fn publish(&self, value: impl Serialize) {
        if let Some(files) = &self.inner
            && files.owner
            && files.write(value).is_err()
        {
            // Never let peers keep reading an old success after a serialization failure.
            let _ = std::fs::remove_file(&files.path);
        }
    }
}

impl Files {
    fn read<T: DeserializeOwned>(&self, ttl: Duration) -> io::Result<T> {
        let mut opts = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = opts.read(true).open(&self.path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::new();
        file.take(LIMIT).read_to_end(&mut bytes)?;
        let (key, at, value): (String, u64, T) = serde_json::from_slice(&bytes)?;
        let now = crate::inline_terminal::monotonic_ns().ok_or(io::ErrorKind::Unsupported)?;
        if key != self.key || now < at || Duration::from_nanos(now - at) > ttl {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(value)
    }

    fn write(&self, value: impl Serialize) -> io::Result<()> {
        let at = crate::inline_terminal::monotonic_ns().ok_or(io::ErrorKind::Unsupported)?;
        let data = serde_json::to_vec(&(&self.key, at, value))?;
        if data.len() as u64 > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
        tmp.write_all(&data)?;
        tmp.persist(&self.path)?;
        Ok(())
    }
}

// Only share data in a private, user-owned runtime directory. Other platforms,
// standalone CLI use and environments without XDG runtime storage stay local.
#[cfg(target_os = "linux")]
fn runtime() -> Option<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let root = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let private = |p: &Path| {
        std::fs::symlink_metadata(p).is_ok_and(|m| {
            // SAFETY: geteuid has no preconditions.
            m.is_dir() && m.mode() & 0o077 == 0 && m.uid() == unsafe { libc::geteuid() }
        })
    };
    if !root.is_absolute() || !private(&root) {
        return None;
    }
    let dir = root.join("tracr-observers");
    if !dir.exists() {
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    }
    private(&dir).then_some(dir)
}

#[cfg(not(target_os = "linux"))]
fn runtime() -> Option<PathBuf> {
    None
}

/// Join overlapping read-only discovery requests. Leave a brief handoff window
/// for waiters but never satisfy a later refresh with a pre-request result.
pub(crate) async fn coalesce<T: Serialize + DeserializeOwned>(
    kind: &str,
    path: &Path,
    read: impl Future<Output = T>,
) -> T {
    let Some(start) = crate::inline_terminal::monotonic_ns() else {
        return read.await;
    };
    let mut channel = Channel::new(kind, path);
    loop {
        match channel.poll::<(u64, T)>(Duration::from_secs(2)) {
            Role::Waiting => tokio::time::sleep(Duration::from_millis(25)).await,
            Role::Snapshot((at, value)) if at >= start => return value,
            Role::Owner => {
                let value = read.await;
                if let Some(now) = crate::inline_terminal::monotonic_ns() {
                    channel.publish((now, &value));
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        drop(channel);
                    });
                }
                return value;
            }
            _ => return read.await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_owner_bounded_reads_and_takeover() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Channel::at(dir.path(), "test", "same").unwrap();
        let mut first = open();
        let mut second = open();
        let ttl = Duration::from_secs(5);
        assert!(matches!(first.poll::<u64>(ttl), Role::Owner));
        assert!(matches!(second.poll::<u64>(ttl), Role::Waiting));
        first.publish(42);
        assert!(matches!(second.poll::<u64>(ttl), Role::Snapshot(42)));
        assert!(matches!(second.poll::<u64>(Duration::ZERO), Role::Local));
        std::fs::write(&first.inner.as_ref().unwrap().path, "{").unwrap();
        assert!(matches!(second.poll::<u64>(ttl), Role::Local));
        drop(first);
        assert!(matches!(second.poll::<u64>(ttl), Role::Owner));
        second.publish(9);
        assert!(matches!(open().poll::<u64>(ttl), Role::Snapshot(9)));
    }
}
