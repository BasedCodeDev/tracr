//! Journaled working-tree effects of moving a captured session.
use crate::{
    capture::{self, Enrollment, SessionLock, Store},
    domain::SessionKey,
    project::{Checkout, PROJECT_DIR},
    transcript::Transcript,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct TranscriptRelink {
    source: Enrollment,
    destination: Option<PathBuf>,
    digest: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    carried: bool,
}

impl TranscriptRelink {
    pub(crate) fn carried_root(&self) -> Option<&Path> {
        self.carried.then_some(&self.source.root)
    }

    pub fn description(&self) -> String {
        match self.destination.as_ref() {
            Some(root) if *root == self.source.root => {
                "Keep the transcript in this worktree.".into()
            }
            Some(root) if self.carried => format!(
                "Carry the transcript with its checkout: {} → {}",
                self.source.path().display(),
                self.target_file(root).display()
            ),
            Some(root) => format!(
                "Move transcript: {} → {}",
                self.source.path().display(),
                self.target_file(root).display()
            ),
            None if self.digest.is_some() => format!(
                "Remove the working-tree transcript and stop capture: {}",
                self.source.path().display()
            ),
            None => "Stop transcript capture. This session has no transcript file yet.".into(),
        }
    }

    fn target_file(&self, root: &Path) -> PathBuf {
        let mut target = self.source.clone();
        target.root = root.to_owned();
        target.path()
    }

    async fn validate_destination(&self, target: &Path) -> Result<(), String> {
        let root = if self.carried {
            Checkout::resolve(target)
                .await?
                .map(|checkout| checkout.root)
        } else {
            destination_root(target).await?
        };
        if root != self.destination {
            return Err(
                "Destination project changed. Inspect the relocation before continuing.".into(),
            );
        }
        Ok(())
    }

    pub(crate) async fn verify_preview(
        planned: Option<&Self>,
        lock: &SessionLock,
        old: &Path,
        target: &Path,
    ) -> Result<(), String> {
        if plan(lock.read()?, old, target, None).await?.as_ref() != planned {
            return Err("Transcript changed. Create a fresh relink preview.".into());
        }
        Ok(())
    }

    pub(crate) async fn verify_folder_preview(
        planned: Option<&Self>,
        lock: &SessionLock,
        old: &Path,
        target: &Path,
        folder: (&Path, &Path),
    ) -> Result<(), String> {
        if plan(lock.read()?, old, target, Some(folder))
            .await?
            .as_ref()
            != planned
        {
            return Err("Transcript changed. Create a fresh folder move preview.".into());
        }
        Ok(())
    }

    pub(crate) async fn apply(&self, lock: &SessionLock, target: &Path) -> Result<(), String> {
        self.validate_destination(target).await?;
        let mut destination = self.source.clone();
        if let Some(root) = &self.destination {
            destination.root = root.clone();
        }
        let expected = self.destination.as_ref().map(|_| &destination);
        let enrollment = lock.read()?;
        if enrollment.as_ref() != Some(&self.source) && enrollment.as_ref() != expected {
            return Err("Transcript capture ownership changed during relocation.".into());
        }
        if self.carried {
            // The atomic folder rename already moved this file. Journal only the
            // ownership update, keeping the bytes and history that traveled with it.
            let target_path = destination.path();
            let contents = owned_file(&destination.root, &target_path, &destination.id)?;
            if contents.as_deref().map(digest) != self.digest {
                return Err(format!(
                    "Transcript changed after preview: {}",
                    target_path.display()
                ));
            }
            if enrollment.as_ref() != expected {
                lock.save(&destination)?;
            }
            return Ok(());
        }
        let source_path = self.source.path();
        let source = owned_file(&self.source.root, &source_path, &self.source.id)?;
        if expected == Some(&self.source) {
            if source.is_none() && self.digest.is_some() {
                return Err(format!("Transcript disappeared: {}", source_path.display()));
            }
            return Ok(());
        }
        if enrollment.as_ref() == expected {
            if source.is_some() {
                return Err(format!(
                    "Transcript source reappeared: {}",
                    source_path.display()
                ));
            }
            if let Some(destination) = expected
                && self.digest.is_some()
                && owned_file(&destination.root, &destination.path(), &destination.id)?.is_none()
            {
                return Err(format!(
                    "Transcript destination disappeared: {}",
                    destination.path().display()
                ));
            }
            // File publication and ownership were already completed before recovery.
            return Ok(());
        }
        if source
            .as_deref()
            .is_some_and(|value| Some(digest(value)) != self.digest)
        {
            return Err(format!(
                "Transcript changed after preview: {}",
                source_path.display()
            ));
        }
        if let Some(destination) = expected {
            let target_path = destination.path();
            let existing = owned_file(&destination.root, &target_path, &destination.id)?;
            match (self.digest.as_ref(), existing, source.as_ref()) {
                (Some(expected_digest), Some(existing), _)
                    if digest(&existing) == *expected_digest => {}
                (Some(_), None, Some(contents)) => {
                    let directory = capture::ensure_transcript_dir(&destination.root)?;
                    let mut file = tempfile::NamedTempFile::new_in(&directory).map_err(error)?;
                    file.write_all(contents.as_bytes()).map_err(error)?;
                    file.as_file().sync_all().map_err(error)?;
                    file.persist_noclobber(&target_path).map_err(error)?;
                }
                (None, None, None) => {}
                _ => {
                    return Err(format!(
                        "Transcript destination has changed: {}",
                        target_path.display()
                    ));
                }
            }
            if self.digest.is_some() {
                sync_directory(&capture::transcript_dir(&destination.root))?;
            }
        }
        if let Some(contents) = source {
            if owned_file(&self.source.root, &source_path, &self.source.id)?.as_ref()
                != Some(&contents)
            {
                return Err(format!(
                    "Transcript changed during relocation: {}",
                    source_path.display()
                ));
            }
            fs::remove_file(&source_path).map_err(error)?;
        }
        let source_directory = capture::transcript_dir(&self.source.root);
        if capture::directory_exists(&self.source.root.join(PROJECT_DIR))?
            && capture::directory_exists(&source_directory)?
        {
            sync_directory(&source_directory)?;
        }
        if enrollment.as_ref() != expected {
            match expected {
                Some(destination) => lock.save(destination)?,
                None => lock.clear()?,
            }
        }
        Ok(())
    }
}

pub(crate) async fn preview(
    state: &Path,
    key: &SessionKey,
    old: &Path,
    target: &Path,
) -> Result<Option<TranscriptRelink>, String> {
    plan(Store::new(state).inspect(key)?, old, target, None).await
}

pub(crate) async fn preview_folder(
    state: &Path,
    key: &SessionKey,
    old: &Path,
    target: &Path,
    folder: (&Path, &Path),
) -> Result<Option<TranscriptRelink>, String> {
    plan(Store::new(state).inspect(key)?, old, target, Some(folder)).await
}

async fn destination_root(target: &Path) -> Result<Option<PathBuf>, String> {
    match Checkout::resolve(target).await? {
        Some(checkout) if checkout.initialized()? => Ok(Some(checkout.root)),
        _ => Ok(None),
    }
}

async fn plan(
    enrollment: Option<Enrollment>,
    old: &Path,
    target: &Path,
    folder: Option<(&Path, &Path)>,
) -> Result<Option<TranscriptRelink>, String> {
    let Some(source) = enrollment else {
        return Ok(None);
    };
    if !old.starts_with(&source.root)
        && !fs::canonicalize(old).is_ok_and(|path| path.starts_with(&source.root))
    {
        return Err("Transcript ownership no longer matches the original session checkout.".into());
    }
    let (destination, carried) = if let Some((from, to)) = folder {
        if let Ok(relative) = source.root.strip_prefix(from) {
            if Checkout::resolve(old).await?.map(|checkout| checkout.root)
                != Some(source.root.clone())
            {
                return Err("The session's checkout changed before the folder move.".into());
            }
            (Some(to.join(relative)), true)
        } else {
            // The target does not yet exist. With no checkout traveling in the
            // source subtree, its current parent determines project ownership.
            (
                destination_root(to.parent().ok_or("Invalid destination folder")?).await?,
                false,
            )
        }
    } else {
        (destination_root(target).await?, false)
    };
    let source_file = owned_file(&source.root, &source.path(), &source.id)?;
    let plan = TranscriptRelink {
        source,
        destination,
        digest: source_file.as_deref().map(digest),
        carried,
    };
    if !plan.carried
        && let Some(root) = &plan.destination
        && root != &plan.source.root
        && let Some(existing) = read_worktree_file(root, &plan.target_file(root))?
        && Some(&existing) != source_file.as_ref()
    {
        return Err(format!(
            "A different transcript already exists at {}",
            plan.target_file(root).display()
        ));
    }
    Ok(Some(plan))
}

fn read_worktree_file(root: &Path, path: &Path) -> Result<Option<String>, String> {
    match fs::canonicalize(root) {
        Ok(resolved) if resolved == root => {}
        Ok(_) => return Err(format!("Transcript checkout changed: {}", root.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    }
    if !capture::directory_exists(&root.join(PROJECT_DIR))?
        || !capture::directory_exists(&capture::transcript_dir(root))?
    {
        return Ok(None);
    }
    capture::read_file(path)
}

fn owned_file(root: &Path, path: &Path, id: &str) -> Result<Option<String>, String> {
    let contents = read_worktree_file(root, path)?;
    if let Some(contents) = &contents
        && Transcript::parse(contents)?.id != id
    {
        return Err(format!("Transcript ownership changed: {}", path.display()));
    }
    Ok(contents)
}

fn digest(text: &str) -> String {
    let hash = text
        .bytes()
        .fold(0x6c62272e07bb014262b821756295c58du128, |hash, byte| {
            (hash ^ u128::from(byte)).wrapping_mul(0x0000000001000000000000000000013b)
        });
    format!("{hash:032x}")
}

fn sync_directory(path: &Path) -> Result<(), String> {
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(error)
}

fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}
