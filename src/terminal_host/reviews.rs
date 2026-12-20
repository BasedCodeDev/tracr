//! Review discovery for windows sharing an older terminal host. The host
//! still owns PTYs. Each launcher publishes only its current review.
use super::{ActiveReview, Runtime};
use crate::domain::SessionKey;
use fs2::FileExt;
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const PREFIX: &str = "review-v1-";
const INTERVAL: Duration = Duration::from_millis(250);

struct Publication {
    review: ActiveReview,
    path: PathBuf,
    _file: File,
    // On Linux the path is relative to /proc/self/fd/<directory>.
    _runtime: Runtime,
}

impl Publication {
    fn new(review: &ActiveReview) -> io::Result<Self> {
        let runtime = Runtime::open()?;
        let dir = runtime.path(".");
        let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(&mut temp, review)?;
        // Lock before making the complete record visible. Never reuse a name
        // while another reader might still have an earlier file open.
        FileExt::try_lock_shared(temp.as_file())?;
        let name = temp.path().file_name().unwrap().to_string_lossy();
        let path = dir.join(format!("{PREFIX}{name}"));
        let file = temp.persist_noclobber(&path)?;
        Ok(Self {
            review: review.clone(),
            path,
            _file: file,
            _runtime: runtime,
        })
    }
}

impl Drop for Publication {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn read_review(path: &Path) -> Option<ActiveReview> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    match FileExt::try_lock_exclusive(&file) {
        Ok(()) => {
            // No publisher holds the shared lock, even after an abrupt exit.
            let _ = fs::remove_file(path);
            None
        }
        Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            serde_json::from_reader(file.take(64 * 1024)).ok()
        }
        Err(_) => None,
    }
}

fn scan(dir: &Path, exclude: Option<&Path>) -> Vec<ActiveReview> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            name.to_string_lossy().starts_with(PREFIX)
                && exclude.and_then(Path::file_name) != Some(name.as_os_str())
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
        .filter_map(|entry| read_review(&entry.path()))
        .collect()
}

/// Live review owners in this user's Tracr runtime, independent of host version.
pub fn active_reviews() -> Vec<ActiveReview> {
    Runtime::open_directory(false)
        .map(|runtime| scan(&runtime.path("."), None))
        .unwrap_or_default()
}

#[derive(Default)]
pub(crate) struct ReviewRegistry {
    publication: Option<Publication>,
    last_scan: Option<Instant>,
    remote: BTreeSet<SessionKey>,
}

impl ReviewRegistry {
    pub(crate) fn sync(&mut self, review: Option<&ActiveReview>) -> &BTreeSet<SessionKey> {
        let published = self.publication.as_ref().map(|p| &p.review);
        let due = self.last_scan.is_none_or(|last| last.elapsed() >= INTERVAL);
        if published != review && (published.is_some() || due) {
            self.publication = review.and_then(|r| Publication::new(r).ok());
        }
        if due {
            self.last_scan = Some(Instant::now());
            let exclude = self.publication.as_ref().map(|p| p.path.as_path());
            self.remote = Runtime::open_directory(false)
                .map(|runtime| {
                    scan(&runtime.path("."), exclude)
                        .into_iter()
                        .map(|r| r.key)
                        .collect()
                })
                .unwrap_or_default();
        }
        &self.remote
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{ProviderId, SourceId};
    use std::process::Command;

    #[test]
    fn review_discovery_without_a_host() {
        const ROLE: &str = "TRACR_TEST_REVIEW_ROLE";
        let run = |role: &str, directory: &Path| {
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "terminal_host::reviews::tests::review_discovery_without_a_host",
                ])
                .env("XDG_RUNTIME_DIR", directory)
                .env(ROLE, role)
                .status()
                .unwrap();
            assert!(status.success());
        };
        let record = ActiveReview {
            key: SessionKey {
                provider: ProviderId("codex".into()),
                source_id: SourceId("fixture".into()),
                native_id: "review".into(),
            },
            pid: 1234,
        };
        match std::env::var(ROLE).as_deref() {
            Ok("publisher") => {
                let root = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
                let mut publisher = ReviewRegistry::default();
                assert!(publisher.sync(Some(&record)).is_empty());
                assert!(publisher.publication.is_some());
                run("observer", &root);
                publisher.sync(None);
                assert!(active_reviews().is_empty());
                // Simulate an owner exiting without running its destructor.
                std::mem::forget(Publication::new(&record).unwrap());
            }
            Ok("observer") => {
                assert_eq!(active_reviews(), std::slice::from_ref(&record));
                assert!(ReviewRegistry::default().sync(None).contains(&record.key));
            }
            _ => {
                let root = tempfile::tempdir().unwrap();
                run("publisher", root.path());
                let dir = root.path().join("tracr");
                #[cfg(windows)]
                let dir = dir.join("runtime");
                assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
                assert!(scan(&dir, None).is_empty());
                assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
            }
        }
    }
}
