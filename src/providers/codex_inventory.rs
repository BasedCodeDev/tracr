//! Native pagination and persisted rollout identities used by saved-session inventories.
use super::codex::{Rpc, SOURCE_KINDS};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Read},
    path::Path,
};
type Result<T> = std::result::Result<T, String>;
fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub(crate) async fn page_threads(
    rpc: &mut Rpc,
    filter: Option<(&str, &str)>,
    db_only: bool,
) -> Result<Vec<(Value, bool)>> {
    let mut rows = Vec::new();
    for archived in [false, true] {
        let mut cursor = Value::Null;
        let mut seen = BTreeSet::new();
        loop {
            let mut params = json!({
                "archived": archived, "cursor": cursor, "limit": 100,
                "modelProviders": [], "useStateDbOnly": db_only,
            });
            if let Some((key, id)) = filter {
                params[key] = json!(id);
            } else {
                params["sourceKinds"] = json!(SOURCE_KINDS);
            }
            let response = rpc.call("thread/list", params).await.map_err(error)?;
            let data = response["data"]
                .as_array()
                .ok_or("Incomplete Codex conversation list.")?;
            rows.extend(data.iter().cloned().map(|thread| (thread, archived)));
            cursor = response
                .get("nextCursor")
                .ok_or("Missing Codex pagination cursor.")?
                .clone();
            match &cursor {
                Value::Null => break,
                Value::String(next) if !next.is_empty() && seen.insert(next.clone()) => {}
                _ => return Err("Invalid or repeated Codex pagination cursor.".into()),
            }
        }
    }
    Ok(rows)
}

// Ordinary thread/list skips saved rollouts without a user message. Discover
// those IDs from the first metadata record and let Codex resolve their current state.
pub(crate) struct Rollout {
    pub(crate) archived: bool,
    pub(crate) parent: Option<String>,
}

pub(crate) fn rollout_ids(home: &Path) -> Result<BTreeMap<String, Rollout>> {
    let mut ids = BTreeMap::new();
    for (folder, archived) in [("sessions", false), ("archived_sessions", true)] {
        let root = home.join(folder);
        match fs::symlink_metadata(&root) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(error(e)),
            Ok(_) => {}
        }
        let mut directories = vec![root];
        while let Some(dir) = directories.pop() {
            if !fs::symlink_metadata(&dir).map_err(error)?.is_dir() {
                return Err(format!(
                    "Invalid Codex rollout directory {}.",
                    dir.display()
                ));
            }
            for entry in fs::read_dir(dir).map_err(error)? {
                let entry = entry.map_err(error)?;
                let file_type = entry.file_type().map_err(error)?;
                if file_type.is_symlink() {
                    return Err(format!(
                        "Unexpected symlink in Codex storage at {}.",
                        entry.path().display()
                    ));
                }
                if file_type.is_dir() {
                    directories.push(entry.path());
                    continue;
                }
                let name = entry.file_name();
                if !name.as_encoded_bytes().starts_with(b"rollout-")
                    || !name.as_encoded_bytes().ends_with(b".jsonl")
                {
                    continue;
                }
                if !file_type.is_file() {
                    return Err(format!("Invalid Codex rollout {}.", entry.path().display()));
                }
                let file = fs::File::open(entry.path()).map_err(error)?;
                let mut line = Vec::new();
                let length = BufReader::new(file)
                    .take(8 * 1024 * 1024 + 1)
                    .read_until(b'\n', &mut line)
                    .map_err(error)?;
                if length > 8 * 1024 * 1024 || line.last() != Some(&b'\n') {
                    return Err(format!(
                        "Cannot read Codex rollout metadata at {}.",
                        entry.path().display()
                    ));
                }
                let row: Value = serde_json::from_slice(&line).map_err(|_| {
                    format!(
                        "Invalid Codex rollout metadata at {}.",
                        entry.path().display()
                    )
                })?;
                let id = row["payload"]["id"]
                    .as_str()
                    .filter(|id| crate::providers::codex::is_thread_id(id))
                    .ok_or("Codex rollout metadata has an invalid thread ID.")?;
                let parent = match &row["payload"]["parent_thread_id"] {
                    Value::Null => None,
                    Value::String(id) if crate::providers::codex::is_thread_id(id) => {
                        Some(id.clone())
                    }
                    _ => return Err(format!("Invalid rollout parent_thread_id for {id}.")),
                };
                if row["type"].as_str() != Some("session_meta")
                    || !name
                        .as_encoded_bytes()
                        .ends_with(format!("-{id}.jsonl").as_bytes())
                    || ids
                        .insert(id.to_owned(), Rollout { archived, parent })
                        .is_some()
                {
                    return Err(format!(
                        "Conflicting Codex rollout identity at {}.",
                        entry.path().display()
                    ));
                }
            }
        }
    }
    Ok(ids)
}
