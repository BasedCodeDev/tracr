//! Native pagination and persisted rollout identities used by saved-session inventories.
use super::codex::{Rpc, SOURCE_KINDS};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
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
#[derive(PartialEq, Eq)]
pub(crate) struct Rollout {
    pub(crate) archived: bool,
    pub(crate) parent: Option<String>,
    attachment: Option<String>,
}

pub(crate) fn rollout_ids(home: &Path) -> Result<BTreeMap<String, Rollout>> {
    let mut ids = BTreeMap::new();
    let mut continuations = BTreeMap::<String, BTreeMap<String, _>>::new();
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
                let compressed = name.as_encoded_bytes().ends_with(b".jsonl.zst");
                let name = if compressed {
                    entry
                        .path()
                        .with_extension("")
                        .file_name()
                        .unwrap()
                        .to_owned()
                } else {
                    name
                };
                if !name.as_encoded_bytes().starts_with(b"rollout-")
                    || !name.as_encoded_bytes().ends_with(b".jsonl")
                {
                    continue;
                }
                if !file_type.is_file() {
                    return Err(format!("Invalid Codex rollout {}.", entry.path().display()));
                }
                if compressed
                    && entry
                        .path()
                        .with_extension("")
                        .try_exists()
                        .map_err(error)?
                {
                    continue;
                }
                let file = fs::File::open(entry.path()).map_err(error)?;
                let row = if compressed {
                    let mut decoder = zstd::stream::read::Decoder::new(file).map_err(error)?;
                    decoder.window_log_max(27).map_err(error)?;
                    crate::relocation_profile::rollout_header(decoder)
                } else {
                    crate::relocation_profile::rollout_header(file)
                }
                .map_err(|e| {
                    format!(
                        "Cannot read Codex rollout metadata at {}: {e}",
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
                let attachment = if row["payload"]["attached_thread"] == true {
                    Some(
                        row["payload"]["forked_from_id"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .ok_or("Missing attachment parent in rollout")?
                            .to_owned(),
                    )
                } else {
                    None
                };
                let rollout = Rollout {
                    archived,
                    parent,
                    attachment,
                };
                let bytes = name.as_encoded_bytes();
                // Codex can continue a thread in rollout-…-THREAD_SEGMENT.jsonl.
                // Defer until the base has been seen, regardless of directory order.
                if row["type"] == "session_meta"
                    && let Some(previous) = row["payload"]["history_base"]["thread_id"].as_str()
                    && let Some((base, segment)) = name
                        .to_str()
                        .and_then(|n| n.strip_suffix(".jsonl"))
                        .and_then(|n| n.rsplit_once('_'))
                    && base.ends_with(&format!("-{id}"))
                    && super::codex::is_thread_id(segment)
                {
                    let chain = continuations.entry(id.to_owned()).or_default();
                    if segment == id
                        || chain
                            .insert(
                                previous.to_owned(),
                                (segment.to_owned(), rollout, entry.path()),
                            )
                            .is_some()
                    {
                        return Err(format!(
                            "Conflicting Codex rollout identity at {}.",
                            entry.path().display()
                        ));
                    }
                    continue;
                }
                if row["type"] != "session_meta"
                    || !bytes.ends_with(format!("-{id}.jsonl").as_bytes())
                    || ids.insert(id.to_owned(), rollout).is_some()
                {
                    return Err(format!(
                        "Conflicting Codex rollout identity at {}.",
                        entry.path().display()
                    ));
                }
            }
        }
    }
    if !continuations.is_empty() {
        use rusqlite::{Connection, OpenFlags};
        let db = Connection::open_with_flags(
            home.join("state_5.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(error)?;
        for (id, mut chain) in continuations {
            let indexed: String = db
                .query_row(
                    "SELECT rollout_path FROM threads WHERE id=?1",
                    [&id],
                    |row| row.get(0),
                )
                .map_err(error)?;
            // Later segments reference the previous segment, not the original
            // thread. Consume one unbranched chain ending at the indexed path.
            let mut cursor = id.clone();
            let mut tail = None;
            let mut seen = BTreeSet::new();
            while let Some((segment, rollout, path)) = chain.remove(&cursor) {
                if !seen.insert(segment.clone()) || ids.get(&id) != Some(&rollout) {
                    return Err(format!(
                        "Conflicting Codex rollout identity at {}.",
                        path.display()
                    ));
                }
                tail = Some(path);
                cursor = segment;
            }
            if !chain.is_empty() || tail.as_deref() != Some(Path::new(&indexed)) {
                return Err(format!(
                    "Incomplete or conflicting Codex rollout chain for {id}."
                ));
            }
        }
    }
    Ok(ids)
}

// Ordinary thread/list deliberately hides attached conversations. The local
// index supplies identity hints only. Codex supplies the actual rows and archive
// partitions, including empty side chats and chats whose parent is hidden.
fn attachments(home: &Path) -> Result<BTreeMap<String, String>> {
    use rusqlite::{Connection, OpenFlags};
    let path = home.join("state_5.sqlite");
    if path.try_exists().map_err(error)? {
        let db =
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(error)?;
        let indexed: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('threads')
             WHERE name='attached_thread_parent_id')",
                [],
                |row| row.get(0),
            )
            .map_err(error)?;
        if indexed {
            let mut query = db
                .prepare(
                    "SELECT id, attached_thread_parent_id FROM threads
                 WHERE attached_thread_parent_id IS NOT NULL",
                )
                .map_err(error)?;
            return query
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(error)?
                .collect::<rusqlite::Result<_>>()
                .map_err(error);
        }
    }
    // A fork alone does not establish an attachment.
    Ok(rollout_ids(home)?
        .into_iter()
        .filter_map(|(id, r)| r.attachment.map(|p| (id, p)))
        .collect())
}

pub(crate) async fn side_chats(
    binary: &Path,
    source: &crate::config::SourceConfig,
) -> Result<Vec<crate::domain::SessionSummary>> {
    use super::codex::{CodexProvider, is_guardian};
    let home = source.home.clone();
    let mut expected = tokio::task::spawn_blocking(move || attachments(&home))
        .await
        .map_err(error)??;
    let parents: BTreeSet<_> = expected.values().cloned().collect();
    if parents.is_empty() {
        return Ok(vec![]);
    }
    let mut rpc = Rpc::start(binary, &source.home).await.map_err(error)?;
    let result = async {
        let mut sessions = BTreeMap::new();
        for parent in parents {
            for (row, archived) in
                page_threads(&mut rpc, Some(("attachedToThreadId", &parent)), true).await?
            {
                let id = row["id"].as_str().ok_or("Missing side chat ID")?;
                if expected.remove(id).is_some_and(|saved| saved != parent) {
                    return Err(format!("Side chat {id} changed parent during discovery."));
                }
                if is_guardian(&row) {
                    continue;
                }
                let chat = CodexProvider::summary(source, row, archived).map_err(error)?;
                if chat.attached_to_thread_id.as_ref() != Some(&parent) {
                    return Err(format!(
                        "Codex did not honor the side chat filter for {parent}."
                    ));
                }
                if sessions.insert(chat.key.clone(), chat).is_some() {
                    return Err("Duplicate side chat in Codex inventory.".into());
                }
            }
        }
        if let Some(id) = expected.keys().next() {
            return Err(format!(
                "Codex omitted indexed side chat {id} from the attachment listing."
            ));
        }
        Ok(sessions.into_values().collect())
    }
    .await;
    rpc.close().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuation_requires_indexed_path_matching_base_and_lineage() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("sessions");
        fs::create_dir(&dir).unwrap();
        let id = "11111111-1111-7111-8111-111111111111";
        let segment = "22222222-2222-7222-8222-222222222222";
        let base = dir.join(format!("rollout-{id}.jsonl"));
        let part = dir.join(format!("rollout-{id}_{segment}.jsonl"));
        let mut row = json!({"type":"session_meta","payload":{"id":id}});
        fs::write(&base, format!("{row}\n")).unwrap();
        fs::write(&part, format!("{row}\n")).unwrap();
        let db = rusqlite::Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE threads(id TEXT, rollout_path TEXT)")
            .unwrap();
        db.execute(
            "INSERT INTO threads VALUES (?,?)",
            [id, part.to_str().unwrap()],
        )
        .unwrap();
        assert!(rollout_ids(home.path()).is_err());
        row["payload"]["history_base"] = json!({"thread_id":id});
        fs::write(&part, format!("{row}\n")).unwrap();
        assert_eq!(rollout_ids(home.path()).unwrap().len(), 1);
        let next = dir.join(format!(
            "rollout-{id}_33333333-3333-7333-8333-333333333333.jsonl"
        ));
        let mut continued = row.clone();
        continued["payload"]["history_base"]["thread_id"] = json!(segment);
        fs::write(&next, format!("{continued}\n")).unwrap();
        assert!(rollout_ids(home.path()).is_err());
        db.execute(
            "UPDATE threads SET rollout_path=?",
            [next.to_str().unwrap()],
        )
        .unwrap();
        assert_eq!(rollout_ids(home.path()).unwrap().len(), 1);
        fs::write(&next, format!("{row}\n")).unwrap();
        assert!(rollout_ids(home.path()).is_err());
        fs::write(&next, format!("{continued}\n")).unwrap();
        row["payload"]["parent_thread_id"] = json!(segment);
        fs::write(&part, format!("{row}\n")).unwrap();
        assert!(rollout_ids(home.path()).is_err());
        row["payload"]["parent_thread_id"] = Value::Null;
        fs::write(&part, format!("{row}\n")).unwrap();
        db.execute(
            "UPDATE threads SET rollout_path=?",
            [base.to_str().unwrap()],
        )
        .unwrap();
        assert!(rollout_ids(home.path()).is_err());
    }
}
