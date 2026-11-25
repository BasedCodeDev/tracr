use super::*;
use crate::tui::bindings::Bindings;
use std::{
    fs,
    io::{self, Write},
    os::fd::AsRawFd,
};
use tempfile::{Builder, NamedTempFile};

pub struct BrowserSettings {
    pub(crate) bindings: Bindings,
    pub(crate) writable_config: Option<PathBuf>,
    pub(crate) notice: Option<String>,
}

fn parse(path: &Path, bytes: &[u8]) -> Result<(FileConfig, Bindings), String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let file: FileConfig = toml::from_str(text).map_err(|e| e.to_string())?;
    file.validate_preview_paths().map_err(|e| e.to_string())?;
    if file.codex_homes.iter().any(|p| p.as_os_str().is_empty()) {
        return Err("codex_homes contains an empty path".into());
    }
    Ok((file, Bindings::from_config(path.to_owned(), text)?))
}

// None means another writer changed the config. Load the new version.
fn reset(path: &Path, target: &Path, bytes: &[u8]) -> io::Result<Option<PathBuf>> {
    let parent = target.parent().expect("regular file has a parent");
    let directory = fs::File::open(parent)?;
    // Coordinate with preview and keybinding saves, which lock the same directory.
    if unsafe { libc::flock(directory.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let unchanged = || -> io::Result<bool> {
        Ok(fs::canonicalize(path)? == target && fs::read(target)? == bytes)
    };
    if !unchanged()? {
        return Ok(None);
    }
    let replacement = NamedTempFile::new_in(parent)?;
    replacement
        .as_file()
        .set_permissions(fs::metadata(target)?.permissions())?;
    replacement.as_file().sync_all()?;
    let mut backup = Builder::new()
        .prefix("config.toml.invalid-")
        .tempfile_in(path.parent().expect("absolute config has a parent"))?;
    backup.write_all(bytes)?;
    backup.as_file().sync_all()?;
    if !unchanged()? {
        return Ok(None);
    }
    let (_, saved) = backup.keep()?;
    fs::File::open(saved.parent().unwrap())?.sync_all()?;
    replacement.persist(target).map_err(|e| {
        io::Error::other(format!(
            "Backup saved to {}. Reset failed: {}",
            saved.display(),
            e.error
        ))
    })?;
    Ok(Some(saved))
}

pub fn resolve_browser(
    env: &Environment,
    cli_homes: &[PathBuf],
) -> Result<(ResolvedConfig, BrowserSettings), ConfigError> {
    let path = env.config_path(None)?;
    let read_error = |source| ConfigError::Read {
        path: path.clone(),
        source,
    };
    let mut settings = BrowserSettings {
        bindings: Bindings::default(),
        writable_config: Some(path.clone()),
        notice: None,
    };
    let file = loop {
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                settings.bindings = Bindings::defaults_at(path.clone());
                break FileConfig::default();
            }
            Err(e) => return Err(read_error(e)),
            Ok(_) => {}
        }
        let target = fs::canonicalize(&path).map_err(read_error)?;
        if !fs::metadata(&target).map_err(read_error)?.is_file() {
            return Err(read_error(io::Error::other("expected a regular file")));
        }
        let bytes = fs::read(&target).map_err(read_error)?;
        match parse(&path, &bytes) {
            Ok((file, bindings)) => {
                settings.bindings = bindings;
                break file;
            }
            Err(reason) => {
                let outcome = match reset(&path, &target, &bytes) {
                    Ok(None) => continue,
                    Ok(Some(saved)) => {
                        settings.bindings = Bindings::defaults_at(path.clone());
                        format!(
                            "Tracr reset the configuration to defaults.\n\nOriginal saved to {}",
                            saved.display()
                        )
                    }
                    Err(error) => {
                        settings.writable_config = None;
                        format!(
                            "Tracr is using defaults for this session. Could not reset {}: {error}",
                            path.display()
                        )
                    }
                };
                settings.notice = Some(format!("{outcome}\n\nConfiguration error:\n{reason}"));
                break FileConfig::default();
            }
        }
    };
    Ok((finish(env, path, cli_homes, file)?, settings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn setup() -> (tempfile::TempDir, Environment, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let env = Environment {
            cwd: dir.path().into(),
            home: Some(dir.path().into()),
            codex_home: None,
            config_home: None,
            state_home: None,
            cache_home: None,
        };
        let path = env.config_path(None).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        (dir, env, path)
    }

    #[test]
    fn invalid_contents_reset_once_and_preserve_original() {
        for bytes in [
            &b"obsolete = true"[..],
            b"codex_homes = [",
            b"\xff",
            b"codex_homes = ['']",
            b"[keybindings]\nobsolete = ['x']",
            b"[preview_overrides.relative]\ncommand = ['run']",
        ] {
            let (dir, env, path) = setup();
            let target = dir.path().join("dotfile");
            fs::write(&target, bytes).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
            symlink(&target, &path).unwrap();
            let (config, settings) = resolve_browser(&env, &[]).unwrap();
            assert_eq!(config.codex_sources[0].home, dir.path().join(".codex"));
            let backup = fs::read_dir(path.parent().unwrap())
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p != &path)
                .unwrap();
            assert!(settings.notice.unwrap().contains(backup.to_str().unwrap()));
            assert_eq!(fs::read(&backup).unwrap(), bytes);
            assert_eq!(fs::read_link(&path).unwrap(), target);
            assert!(fs::read(&target).unwrap().is_empty());
            assert_eq!(
                fs::metadata(target).unwrap().permissions().mode() & 0o777,
                0o640
            );
            assert!(resolve_browser(&env, &[]).unwrap().1.notice.is_none());
        }
    }

    #[test]
    fn valid_and_missing_files_need_no_repair() {
        let (_dir, env, path) = setup();
        assert!(resolve_browser(&env, &[]).unwrap().1.notice.is_none());
        assert!(!path.exists());
        fs::write(&path, "keybindings = {}").unwrap();
        assert!(resolve_browser(&env, &[]).unwrap().1.notice.is_none());
        assert_eq!(fs::read_to_string(path).unwrap(), "keybindings = {}");
    }

    #[test]
    fn unwritable_config_directory_allows_in_memory_defaults() {
        let (_dir, env, path) = setup();
        fs::write(&path, "invalid = true").unwrap();
        let parent = path.parent().unwrap();
        fs::set_permissions(parent, fs::Permissions::from_mode(0o500)).unwrap();
        let result = resolve_browser(&env, &[]);
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
        // Privileged processes can still repair the file in a read-only directory.
        let settings = result.unwrap().1;
        if unsafe { libc::geteuid() } != 0 {
            assert!(settings.writable_config.is_none());
            assert!(
                settings
                    .notice
                    .unwrap()
                    .contains("defaults for this session")
            );
            assert_eq!(fs::read_to_string(path).unwrap(), "invalid = true");
        }
    }

    #[test]
    fn concurrent_recovery_creates_one_backup() {
        let (_dir, env, path) = setup();
        fs::write(&path, "obsolete = true").unwrap();
        std::thread::scope(|scope| {
            let runs: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| resolve_browser(&env, &[]).unwrap().1.notice.is_some()))
                .collect();
            assert_eq!(
                runs.into_iter()
                    .map(|r| r.join().unwrap())
                    .filter(|v| *v)
                    .count(),
                1
            );
        });
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 2);
    }
}
