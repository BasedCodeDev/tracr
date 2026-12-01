use super::{Approval, Location, Recipe};
use crate::config::{PreviewOverrides, absolute_path, preview_overrides};
use crate::project::{LAUNCHER, PROJECT_DIR};
use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    io::Write,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};
use toml_edit::{Array, DocumentMut, Item, Table, value};

#[derive(Clone)]
pub(super) struct Checkout {
    pub locations: [Location; 3],
    pub repository: PathBuf,
}

impl Checkout {
    pub async fn resolve(folder: &Path) -> Result<Self, String> {
        let root = crate::git::checkout_path(folder)
            .await
            .map_err(|error| format!("Cannot resolve the terminal's Git checkout: {error}"))?
            .ok_or("The terminal needs a Git checkout to run a preview.")?;
        let dirs = crate::git::resolve_directory(&root).await?;
        let locations = [root.clone(), root.join(".git"), dirs.git_dir].map(Location::read);
        let [root, marker, git_dir] = locations;
        let locations = [
            root.map_err(|error| format!("Cannot inspect checkout: {error}"))?,
            marker.map_err(|error| format!("Cannot inspect checkout marker: {error}"))?,
            git_dir.map_err(|error| format!("Cannot inspect Git directory: {error}"))?,
        ];
        Ok(Self {
            locations,
            repository: dirs.common_dir,
        })
    }

    pub fn root(&self) -> &Path {
        &self.locations[0].path
    }

    pub fn recipe(&self, scope: Scope, command: Vec<String>) -> Recipe {
        let approval = match scope {
            Scope::Shared => Approval::Shared(self.repository.clone(), command.clone()),
            Scope::Local => Approval::Override(self.root().to_owned(), command.clone()),
        };
        Recipe {
            locations: self.locations.clone(),
            command,
            approval,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(super) enum Scope {
    Shared,
    Local,
}

#[derive(Clone)]
pub(super) enum Change {
    Command(Scope, Vec<String>),
    ClearOverride,
}

#[derive(Clone, Hash, PartialEq, Eq)]
pub(crate) struct Snapshot {
    filename: PathBuf,
    target: PathBuf,
    contents: Option<String>,
    launcher: bool,
}

impl Snapshot {
    pub(crate) fn read(filename: PathBuf) -> io::Result<Self> {
        Self::read_file(filename, false)
    }

    fn read_file(filename: PathBuf, launcher: bool) -> io::Result<Self> {
        if launcher {
            match fs::symlink_metadata(filename.parent().expect("launcher has a parent")) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => return Err(io::Error::other("Expected a regular project directory")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        match fs::symlink_metadata(&filename) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self {
                target: filename.clone(),
                filename,
                contents: None,
                launcher,
            }),
            Err(error) => Err(error),
            Ok(metadata) => {
                if launcher && !metadata.is_file() {
                    return Err(io::Error::other("Expected a regular launcher file"));
                }
                let target = fs::canonicalize(&filename)?;
                if !fs::metadata(&target)?.is_file() {
                    return Err(io::Error::other("Expected a regular file"));
                }
                let contents = Some(fs::read_to_string(&target)?);
                Ok(Self {
                    filename,
                    target,
                    contents,
                    launcher,
                })
            }
        }
    }

    pub(crate) fn document(&self) -> Result<DocumentMut, String> {
        self.contents
            .as_deref()
            .unwrap_or_default()
            .parse()
            .map_err(|error| format!("{}: {error}", self.filename.display()))
    }

    fn unchanged(&self) -> Result<(), String> {
        match Self::read_file(self.filename.clone(), self.launcher) {
            Ok(current) if current == *self => Ok(()),
            Ok(_) => Err(format!(
                "Settings changed on disk. Reload the settings and try again.\n{}",
                self.filename.display()
            )),
            Err(error) => Err(format!(
                "Cannot recheck {}: {error}",
                self.filename.display()
            )),
        }
    }

    pub(crate) fn write(&self, document: DocumentMut) -> Result<(), String> {
        // An advisory lock on the parent serializes Tracr writers without adding
        // a lockfile to a checkout. External edits are detected by the snapshot.
        let parent = self
            .target
            .parent()
            .expect("absolute file path has a parent");
        let save = || -> io::Result<fs::File> {
            fs::create_dir_all(parent)?;
            let directory = fs::File::open(parent)?;
            // SAFETY: the descriptor remains live while the lock is held.
            if unsafe { libc::flock(directory.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(directory)
        };
        let report = |error| format!("Cannot save {}: {error}", self.filename.display());
        self.unchanged()?;
        let _directory = save().map_err(report)?;
        self.unchanged()?;
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(report)?;
        if self.contents.is_some() {
            let permissions = fs::metadata(&self.target).map_err(report)?.permissions();
            temp.as_file()
                .set_permissions(permissions)
                .map_err(report)?;
        }
        temp.write_all(document.to_string().as_bytes())
            .map_err(report)?;
        temp.as_file().sync_all().map_err(report)?;
        self.unchanged()?;
        if self.contents.is_some() {
            temp.persist(&self.target)
        } else {
            temp.persist_noclobber(&self.target)
        }
        .map_err(|error| report(error.error))?;
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Settings {
    pub checkout: Checkout,
    shared: Result<Snapshot, String>,
    local: Result<Snapshot, String>,
    overrides: Result<PreviewOverrides, String>,
    local_path: Option<PathBuf>,
}

impl Settings {
    pub(super) fn version(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.checkout.locations.hash(&mut hasher);
        self.shared.hash(&mut hasher);
        self.local.hash(&mut hasher);
        hasher.finish()
    }

    pub fn read(checkout: Checkout, config: Option<&Path>) -> Self {
        let snapshot = |path: PathBuf| {
            Snapshot::read(path.clone())
                .map_err(|error| format!("Cannot read {}: {error}", path.display()))
        };
        let shared = launcher_snapshot(checkout.root());
        let local = config
            .map(|path| snapshot(path.to_owned()))
            .unwrap_or_else(|| Err("No Tracr config path is available.".into()));
        let overrides = match &local {
            Ok(file) => preview_overrides(file.contents.as_deref().unwrap_or_default())
                .map_err(|error| format!("{}: {error}", file.filename.display())),
            Err(_) if config.is_none() => Ok(PreviewOverrides::new()),
            Err(error) => Err(error.clone()),
        };
        Self {
            checkout,
            shared,
            local,
            overrides,
            local_path: config.map(Path::to_owned),
        }
    }

    pub fn reload(&self) -> Self {
        // Preserve the requested filename even when rereading a malformed file.
        Self::read(self.checkout.clone(), self.local_path())
    }

    pub fn local_path(&self) -> Option<&Path> {
        self.local_path.as_deref()
    }

    fn local_keys(&self) -> Result<Vec<&PathBuf>, &str> {
        self.overrides
            .as_ref()
            .map_err(String::as_str)
            .map(|overrides| {
                overrides
                    .keys()
                    .filter(|path| {
                        absolute_path(path, Path::new("/"))
                            .is_ok_and(|path| path == self.checkout.root())
                    })
                    .collect()
            })
    }

    pub fn has_override(&self) -> bool {
        self.local_keys().is_ok_and(|keys| !keys.is_empty())
    }

    pub fn shared_command(&self) -> Result<Option<Vec<String>>, String> {
        read_command(self.shared.as_ref().map_err(Clone::clone)?)
    }

    pub fn effective(&self) -> Result<Option<(Scope, Vec<String>)>, String> {
        if let Some(key) = self.local_keys()?.last() {
            let command = self.overrides.as_ref().expect("keys require overrides")[*key]
                .command
                .clone();
            validate(&command)?;
            return Ok(Some((Scope::Local, command)));
        }
        Ok(self
            .shared_command()?
            .map(|command| (Scope::Shared, command)))
    }

    pub fn scope_available(&self, scope: Scope) -> Result<(), String> {
        match scope {
            Scope::Local => {
                self.local.as_ref().map_err(Clone::clone)?;
                self.overrides.as_ref().map_err(Clone::clone)?;
            }
            Scope::Shared => {
                if self.has_override() {
                    return Err("Clear the checkout override to use the shared command.".into());
                }
                self.overrides.as_ref().map_err(Clone::clone)?;
                let file = self.shared.as_ref().map_err(Clone::clone)?;
                if file.target != file.filename {
                    return Err("The shared settings point outside this checkout. Save to this checkout only instead.".into());
                }
                file.document()?;
            }
        }
        Ok(())
    }

    pub fn write(&self, change: &Change) -> Result<Self, String> {
        if !self.checkout.locations.iter().all(Location::still_present) {
            return Err("The checkout changed while saving preview settings.".into());
        }
        match change {
            Change::Command(Scope::Shared, command) => {
                self.scope_available(Scope::Shared)?;
                if let Ok(local) = &self.local {
                    local.unchanged()?;
                }
                let file = self.shared.as_ref().map_err(Clone::clone)?;
                let mut document = file.document()?;
                document["command"] = with_command(document.get("command"), command);
                file.write(document)?;
            }
            Change::Command(Scope::Local, _) | Change::ClearOverride => {
                self.scope_available(Scope::Local)?;
                let file = self.local.as_ref().map_err(Clone::clone)?;
                let mut document = file.document()?;
                let keys = self.local_keys()?;
                if document.get("preview_overrides").is_none() {
                    document["preview_overrides"] = Item::Table(Table::new());
                }
                let entries = document["preview_overrides"]
                    .as_table_like_mut()
                    .ok_or("Invalid preview_overrides table.")?;
                match change {
                    Change::Command(_, command) => {
                        let key = keys
                            .last()
                            .map_or(self.checkout.root(), |path| path.as_path());
                        let key = key
                            .to_str()
                            .ok_or("Tracr config requires a UTF-8 checkout path.")?;
                        if !entries.contains_key(key) {
                            entries.insert(key, Item::Table(Table::new()));
                        }
                        let entry = entries
                            .get_mut(key)
                            .and_then(Item::as_table_like_mut)
                            .ok_or("Invalid checkout override table.")?;
                        entry.insert("command", with_command(entry.get("command"), command));
                    }
                    Change::ClearOverride => {
                        for key in keys {
                            if let Some(key) = key.to_str() {
                                entries.remove(key);
                            }
                        }
                    }
                }
                file.write(document)?;
            }
        }
        Ok(self.reload())
    }
}

fn launcher_snapshot(root: &Path) -> Result<Snapshot, String> {
    let path = root.join(PROJECT_DIR).join(LAUNCHER);
    Snapshot::read_file(path.clone(), true)
        .map_err(|error| format!("Cannot read {}: {error}", path.display()))
}

fn read_command(snapshot: &Snapshot) -> Result<Option<Vec<String>>, String> {
    let document = snapshot.document()?;
    let Some(item) = document.get("command") else {
        return Ok(None);
    };
    let command = item
        .as_array()
        .and_then(|array| {
            array
                .iter()
                .map(|arg| arg.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| {
            format!(
                "{}: Preview command must be an array of strings.",
                snapshot.filename.display()
            )
        })?;
    validate(&command).map_err(|error| format!("{}: {error}", snapshot.filename.display()))?;
    Ok(Some(command))
}

pub(crate) struct LauncherImport {
    checkout: crate::project::Checkout,
    target: Snapshot,
    command: Vec<String>,
}

impl LauncherImport {
    pub(crate) fn offer(checkout: &crate::project::Checkout) -> Result<Option<Self>, String> {
        let target = launcher_snapshot(&checkout.root)?;
        if target.contents.is_some() {
            return Ok(None);
        }
        let legacy = checkout.root.join(".tracr-preview.toml");
        let legacy = Snapshot::read(legacy.clone())
            .map_err(|error| format!("Cannot read {}: {error}", legacy.display()))?;
        Ok(read_command(&legacy)?.map(|command| Self {
            checkout: checkout.clone(),
            target,
            command,
        }))
    }

    pub(crate) fn command(&self) -> &[String] {
        &self.command
    }

    pub(crate) async fn apply(self) -> Result<(), String> {
        if crate::project::Checkout::resolve(&self.checkout.root)
            .await?
            .as_ref()
            != Some(&self.checkout)
            || !self.checkout.initialized()?
        {
            return Err("The selected agent project changed before importing its launcher.".into());
        }
        let mut document = DocumentMut::new();
        document["command"] = with_command(None, &self.command);
        self.target.write(document)
    }
}

fn with_command(previous: Option<&Item>, command: &[String]) -> Item {
    let mut array: Array = command.iter().map(String::as_str).collect();
    if let Some(previous) = previous.and_then(Item::as_value) {
        *array.decor_mut() = previous.decor().clone();
    }
    value(array)
}

pub(super) fn validate(command: &[String]) -> Result<(), String> {
    if command
        .first()
        .is_none_or(|program| program.trim().is_empty())
    {
        return Err("Enter an executable and any arguments.".into());
    }
    if command.iter().any(|argument| argument.contains('\0')) {
        return Err("Remove control characters from the command.".into());
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn test_checkout(root: &Path) -> Checkout {
    let git = root.join(".git");
    fs::create_dir_all(&git).unwrap();
    fs::create_dir_all(root.join(PROJECT_DIR)).unwrap();
    Checkout {
        locations: [root.to_owned(), git.clone(), git.clone()]
            .map(|path| Location::read(path).unwrap()),
        repository: git,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_changed_settings_and_unwritable_destination() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = test_checkout(&temp.path().join("worktree"));
        let file = checkout.root().join(PROJECT_DIR).join(LAUNCHER);
        let parent = temp.path().join("settings");
        let config = parent.join("config.toml");
        let settings = Settings::read(checkout, Some(&config));
        let command = vec!["/bin/true".to_owned()];
        fs::write(
            &file,
            "# another editor\ncommand = [\"/bin/false\"] # keep note\nlabel = \"review\"\n",
        )
        .unwrap();
        let error = settings
            .write(&Change::Command(Scope::Shared, command.clone()))
            .err()
            .unwrap();
        assert!(error.contains("Settings changed on disk"), "{error}");
        assert!(fs::read_to_string(&file).unwrap().contains("/bin/false"));
        settings
            .reload()
            .write(&Change::Command(Scope::Shared, command.clone()))
            .unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "# another editor\ncommand = [\"/bin/true\"] # keep note\nlabel = \"review\"\n"
        );

        fs::write(
            &parent,
            "An existing file prevents this directory from being created",
        )
        .unwrap();
        let result = settings.write(&Change::Command(Scope::Local, command));
        assert!(result.is_err());
        assert!(!config.exists());
        assert!(
            fs::read_to_string(parent)
                .unwrap()
                .starts_with("An existing file")
        );
    }

    #[test]
    fn malformed_shared_settings_allow_a_local_override() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = test_checkout(&temp.path().join("worktree"));
        let file = checkout.root().join(PROJECT_DIR).join(LAUNCHER);
        let config = temp.path().join("active.toml");
        let malformed = "command = [";
        fs::write(&file, malformed).unwrap();
        fs::write(&config, "# keep\npreview_overrides = {}\n").unwrap();
        let settings = Settings::read(checkout, Some(&config));
        let command = vec!["program".into(), "one argument".into()];
        assert!(settings.scope_available(Scope::Shared).is_err());
        let updated = settings
            .write(&Change::Command(Scope::Local, command.clone()))
            .unwrap();
        assert_eq!(updated.effective().unwrap(), Some((Scope::Local, command)));
        assert_eq!(fs::read_to_string(file).unwrap(), malformed);
        assert!(fs::read_to_string(config).unwrap().starts_with("# keep"));
    }

    #[test]
    fn launcher_uses_new_shared_file_and_keeps_checkout_override_precedence() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = test_checkout(&temp.path().join("worktree"));
        fs::write(
            checkout.root().join(".tracr-preview.toml"),
            "command = [\"old\"]",
        )
        .unwrap();
        let config = temp.path().join("config.toml");
        let settings = Settings::read(checkout, Some(&config));
        assert_eq!(settings.effective().unwrap(), None);

        let shared = vec!["preview".into(), "one argument".into()];
        let settings = settings
            .write(&Change::Command(Scope::Shared, shared.clone()))
            .unwrap();
        assert_eq!(
            settings.effective().unwrap(),
            Some((Scope::Shared, shared.clone()))
        );

        let local = vec!["local".into(), "with spaces".into()];
        let settings = settings
            .write(&Change::Command(Scope::Local, local.clone()))
            .unwrap();
        assert_eq!(settings.effective().unwrap(), Some((Scope::Local, local)));
        let settings = settings.write(&Change::ClearOverride).unwrap();
        assert_eq!(settings.effective().unwrap(), Some((Scope::Shared, shared)));
    }

    #[test]
    fn launcher_write_refuses_a_replaced_project_directory_symlink() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = test_checkout(&temp.path().join("worktree"));
        let project = checkout.root().join(PROJECT_DIR);
        let external = temp.path().join("other-directory");
        fs::create_dir(&external).unwrap();
        let settings = Settings::read(checkout, None);
        fs::remove_dir(&project).unwrap();
        std::os::unix::fs::symlink(&external, &project).unwrap();

        assert!(
            settings
                .write(&Change::Command(Scope::Shared, vec!["preview".into()]))
                .is_err()
        );
        assert!(!external.join(LAUNCHER).exists());
    }

    #[test]
    fn local_save_preserves_settings_changed_after_reading() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = test_checkout(&temp.path().join("worktree"));
        let config = temp.path().join("config.toml");
        fs::write(&config, "").unwrap();
        let settings = Settings::read(checkout, Some(&config));
        let updated = "# written by another editor\ncodex_homes = []\n";
        fs::write(&config, updated).unwrap();

        let result = settings.write(&Change::Command(Scope::Local, vec!["program".into()]));
        assert!(result.err().unwrap().contains("Settings changed on disk"));
        assert_eq!(fs::read_to_string(config).unwrap(), updated);
    }
}
