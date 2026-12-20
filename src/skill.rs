//! The installed copy travels with its exact previous contents as a receipt.
//! A missing receipt, symlink or local edit makes the skill unmanaged.
use crate::config::Environment;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const SKILL: &[u8] = include_bytes!("../skills/tracr/SKILL.md");
const RECEIPT: &str = ".tracr-installed";

#[derive(clap::Subcommand)]
pub enum Command {
    /// Install or update an unchanged Tracr-managed copy.
    Install,
    /// Report absent, current, outdated or modified.
    Status,
    /// Remove only an unchanged Tracr-managed copy.
    Uninstall,
}

pub fn run(command: Command, env: &Environment, homes: &[PathBuf]) -> Result<Value, String> {
    let home = match homes {
        [] => env
            .codex_home
            .clone()
            .or_else(|| env.home.as_ref().map(|p| p.join(".codex")))
            .ok_or("Cannot determine the Codex home.")?,
        [home] => home.clone(),
        _ => return Err("Choose one --codex-home for skill management.".into()),
    };
    let folder = crate::config::absolute_path(&home, &env.cwd)
        .map_err(|e| e.to_string())?
        .join("skills/tracr");
    manage(command, &folder, SKILL).map_err(|e| format!("{}: {e}", folder.display()))
}

fn inspect(dir: &Path, bundled: &[u8]) -> io::Result<&'static str> {
    match dir.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok("absent"),
        Err(e) => return Err(e),
        Ok(m) if !m.is_dir() || m.is_symlink() => return Ok("modified"),
        _ => {}
    }
    for name in ["SKILL.md", RECEIPT] {
        match dir.join(name).symlink_metadata() {
            Ok(m) if m.is_file() && !m.is_symlink() => (),
            Ok(_) => return Ok("modified"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok("modified"),
            Err(e) => return Err(e),
        }
    }
    let bytes = fs::read(dir.join("SKILL.md"))?;
    Ok(if bytes != fs::read(dir.join(RECEIPT))? {
        "modified"
    } else if bytes == bundled {
        "current"
    } else {
        "outdated"
    })
}

fn manage(command: Command, dir: &Path, bundled: &[u8]) -> io::Result<Value> {
    let before = inspect(dir, bundled)?;
    let status = match (command, before) {
        (Command::Status, _) | (Command::Install, "current") | (Command::Uninstall, "absent") => {
            before
        }
        (_, "modified") => {
            return Err(io::Error::other(
                "Local or unmanaged skill preserved. Inspect it before replacing or removing it.",
            ));
        }
        (Command::Install, _) => {
            if before == "absent" {
                fs::create_dir_all(dir.parent().unwrap())?;
                fs::create_dir(dir)?;
            }
            for name in [RECEIPT, "SKILL.md"] {
                let mut staged = tempfile::NamedTempFile::new_in(dir)?;
                staged.write_all(bundled)?;
                if before == "absent" {
                    staged.persist_noclobber(dir.join(name))?;
                } else {
                    staged.persist(dir.join(name))?;
                }
            }
            "current"
        }
        (Command::Uninstall, _) => {
            fs::remove_file(dir.join("SKILL.md"))?;
            fs::remove_file(dir.join(RECEIPT))?;
            if dir.read_dir()?.next().is_none() {
                fs::remove_dir(dir)?;
            }
            "absent"
        }
    };
    Ok(json!({"schema_version":1,"path":dir.join("SKILL.md"),"status":status,"error":null}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn upgrade_only_an_unchanged_copy() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("tracr");
        manage(Command::Install, &dir, b"previous").unwrap();
        assert_eq!(inspect(&dir, SKILL).unwrap(), "outdated");
        manage(Command::Install, &dir, SKILL).unwrap();
        assert_eq!(fs::read(dir.join("SKILL.md")).unwrap(), SKILL);
        fs::write(dir.join("SKILL.md"), "edited").unwrap();
        for cmd in [Command::Install, Command::Uninstall] {
            assert!(manage(cmd, &dir, SKILL).is_err());
            assert_eq!(fs::read(dir.join("SKILL.md")).unwrap(), b"edited");
        }
    }
}
