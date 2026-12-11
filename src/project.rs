//! Agent project layout and checkout identity.
use crate::git;
use serde::Deserialize;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub const PROJECT_DIR: &str = ".aiproj";
pub const MARKER: &str = "project";
pub const LAUNCHER: &str = "launcher";
pub const TRANSCRIPTS: &str = "transcripts";

const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub root: PathBuf,
    pub common_dir: PathBuf,
}

#[derive(Deserialize)]
struct Marker {
    version: u32,
}

impl Checkout {
    pub async fn resolve(folder: &Path) -> Result<Option<Self>, String> {
        let directory = match git::resolve_directory(folder).await {
            Ok(directory) => directory,
            Err(error) if error.starts_with("fatal: not a git repository") => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(git::checkout_path(folder).await?.map(|root| Self {
            root,
            common_dir: directory.common_dir,
        }))
    }

    pub fn project_dir(&self) -> PathBuf {
        self.root.join(PROJECT_DIR)
    }

    pub fn initialized(&self) -> Result<bool, String> {
        initialized(&self.root)
    }

    pub fn create(&self) -> Result<(), String> {
        create(&self.root)
    }
}

pub(crate) fn initialized(root: &Path) -> Result<bool, String> {
    let dir = root.join(PROJECT_DIR);
    if !is_project_dir(&dir)? {
        return Ok(false);
    }
    let path = dir.join(MARKER);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(format!("{} is not a regular file", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(path_error(&path, error)),
    }
    let text = fs::read_to_string(&path).map_err(|error| path_error(&path, error))?;
    let marker: Marker = toml::from_str(&text)
        .map_err(|error| format!("Invalid project marker {}: {error}", path.display()))?;
    if marker.version != VERSION {
        return Err(format!(
            "Unsupported project version {} in {}",
            marker.version,
            path.display()
        ));
    }
    Ok(true)
}

pub(crate) fn create(root: &Path) -> Result<(), String> {
    let dir = root.join(PROJECT_DIR);
    match fs::create_dir(&dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(path_error(&dir, error)),
    }
    if !is_project_dir(&dir)? {
        return Err(format!(
            "Project directory is unavailable: {}",
            dir.display()
        ));
    }
    let mut marker =
        tempfile::NamedTempFile::new_in(&dir).map_err(|error| path_error(&dir, error))?;
    writeln!(marker, "version = {VERSION}").map_err(|error| path_error(&dir, error))?;
    let path = dir.join(MARKER);
    match marker.persist_noclobber(&path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists && initialized(root)? => {
            Ok(())
        }
        Err(error) => Err(path_error(&path, error.error)),
    }
}

fn is_project_dir(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(format!("{} is not a regular directory", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(path_error(path, error)),
    }
}

fn path_error(path: &Path, error: io::Error) -> String {
    format!("{}: {error}", path.display())
}

pub(crate) async fn remote_project_name(common_dir: &Path) -> Option<String> {
    git::read(
        common_dir,
        &["config", "--get-regexp", "^remote[.].*[.]url$"],
    )
    .await
    .ok()
    .and_then(|value| {
        String::from_utf8_lossy(&value)
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split_once(' ')?;
                Some((key != "remote.origin.url", key, remote_name(value)?))
            })
            .min_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)))
            .map(|(_, _, name)| name)
    })
}

pub fn name(repository: &git::Repository) -> String {
    repository.remote_name.clone().unwrap_or_else(|| {
        repository
            .worktrees
            .first()
            .map(|worktree| worktree.path.as_path())
            .unwrap_or(repository.common_dir.as_path())
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Agent project".into())
    })
}

fn remote_name(remote: &str) -> Option<String> {
    let remote = remote.trim().trim_end_matches('/');
    let path = match remote.split_once("://") {
        Some((_, remainder)) => remainder.split_once('/')?.1,
        None => remote,
    };
    let name = path.rsplit('/').next()?.rsplit(':').next()?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::Command;

    pub(crate) fn git_fixture(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{:?}: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn project_groups_linked_worktrees_and_keeps_capture_per_checkout() {
        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().join("checkout");
        let linked = temp.path().join("linked");
        let cloned = temp.path().join("clone");
        fs::create_dir(&primary).unwrap();
        git_fixture(&primary, &["init"]);
        git_fixture(
            &primary,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "--allow-empty",
                "-m",
                "Initial",
            ],
        );
        git_fixture(
            &primary,
            &["worktree", "add", "-b", "linked", linked.to_str().unwrap()],
        );
        git_fixture(
            temp.path(),
            &["clone", primary.to_str().unwrap(), cloned.to_str().unwrap()],
        );

        assert_eq!(Checkout::resolve(Path::new("/")).await.unwrap(), None);
        let nested = linked.join("nested");
        fs::create_dir(&nested).unwrap();
        let main = Checkout::resolve(&primary).await.unwrap().unwrap();
        let worktree = Checkout::resolve(&nested).await.unwrap().unwrap();
        let independent = Checkout::resolve(&cloned).await.unwrap().unwrap();
        assert_eq!(worktree.root, linked);
        assert_eq!(main.common_dir, worktree.common_dir);
        assert_ne!(main.common_dir, independent.common_dir);

        let repo = git::inventory(&worktree.common_dir).await.unwrap();
        assert_eq!(name(&repo), "checkout");
        git_fixture(
            &primary,
            &[
                "remote",
                "add",
                "upstream",
                "https://example.test/team/other.git",
            ],
        );
        let repo = git::inventory(&main.common_dir).await.unwrap();
        assert_eq!(name(&repo), "other");
        git_fixture(
            &primary,
            &[
                "remote",
                "add",
                "origin",
                "git@example.test:team/Project.git",
            ],
        );
        let repo = git::inventory(&worktree.common_dir).await.unwrap();
        assert_eq!(name(&repo), "Project");
        assert_eq!(repo.worktrees.len(), 2);

        let mut browser = crate::browser::Browser::new(vec![]);
        browser.install_repository(repo);
        let clone = git::inventory(&independent.common_dir).await.unwrap();
        browser.install_repository(clone);
        let projects = browser.project_results("CHECK");
        // The original matches its local alias and the clone matches its origin.
        assert_eq!(projects.len(), 2);
        assert_eq!(projects[0].root, cloned);
        assert_eq!(projects[1].root, primary);
        assert_eq!(browser.project_results("oJe")[0], projects[1]);
        assert!(browser.project_results("linked").is_empty());

        assert!(!worktree.initialized().unwrap());
        assert!(!main.initialized().unwrap());
        worktree.create().unwrap();
        worktree.create().unwrap();
        assert!(worktree.initialized().unwrap());
        assert!(!main.initialized().unwrap());
        assert!(!independent.initialized().unwrap());
        assert_eq!(
            fs::read_to_string(worktree.project_dir().join(MARKER)).unwrap(),
            "version = 1\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn marker_rejects_symlinks_and_preserves_unknown_versions() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = Checkout {
            root: temp.path().to_path_buf(),
            common_dir: PathBuf::new(),
        };
        let target = tempfile::tempdir().unwrap();
        let dir = checkout.project_dir();
        std::os::unix::fs::symlink(target.path(), &dir).unwrap();
        assert!(checkout.initialized().is_err());
        assert!(checkout.create().is_err());
        assert!(!target.path().join(MARKER).exists());
        fs::remove_file(&dir).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(MARKER), "version = 2\n").unwrap();
        assert!(checkout.initialized().is_err());
        assert!(checkout.create().is_err());
        assert_eq!(
            fs::read_to_string(dir.join(MARKER)).unwrap(),
            "version = 2\n"
        );
    }
}
