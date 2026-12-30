//! Read-only discovery of the saved sessions affected by a workspace relink.
use crate::{
    config::SourceConfig,
    domain::{FolderStatus, SessionSummary, classify_folder},
    providers::{
        codex::{CodexProvider, Rpc, is_guardian, subagent},
        codex_inventory::{Rollout, page_threads, rollout_ids},
        codex_live::OperationalClient,
    },
    relocation,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Relation {
    Root,
    Spawned,
    Attached,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub session: SessionSummary,
    pub parent: Option<String>,
    pub relation: Relation,
    pub target: PathBuf,
    pub depth: usize,
}

fn lineage(thread: &Value) -> Result<(Option<String>, Relation)> {
    let field = |name: &str| match &thread[name] {
        Value::Null => Ok(None),
        Value::String(id) if !id.is_empty() => Ok(Some(id.as_str())),
        _ => Err(format!("Invalid {name} for session {}.", thread["id"])),
    };
    let attached = field("attachedToThreadId")?;
    let agent = subagent(thread);
    let spawned = field("parentThreadId")?;
    // Older source metadata contains the spawn parent even when listing omits it.
    let source = thread["source"]
        .get("subAgent")
        .or_else(|| thread["source"].get("subagent"));
    let spawn = source.and_then(|v| v.get("threadSpawn").or_else(|| v.get("thread_spawn")));
    let embedded = spawn
        .filter(|_| thread["forkedFromId"].is_null())
        .and_then(|v| {
            v.get("parentThreadId")
                .or_else(|| v.get("parent_thread_id"))
        })
        .and_then(Value::as_str);
    let parents: BTreeSet<_> = [attached, spawned, embedded]
        .into_iter()
        .flatten()
        .collect();
    if parents.len() > 1
        || parents
            .iter()
            .any(|p| Some(*p) == thread["id"].as_str() || p.is_empty())
    {
        return Err(format!(
            "Conflicting parent identity for session {}.",
            thread["id"]
        ));
    }
    let relation = if attached.is_some() {
        Relation::Attached
    } else if !parents.is_empty() {
        Relation::Spawned
    } else if agent.is_some() {
        return Err(format!(
            "Cannot establish the parent of managed session {}.",
            thread["id"]
        ));
    } else {
        Relation::Root
    };
    Ok((parents.first().map(|id| (*id).to_owned()), relation))
}

async fn read_detail(
    binary: &Path,
    source: &SourceConfig,
    rpc: &mut Rpc,
    id: &str,
) -> Result<Value> {
    let params = serde_json::json!({"threadId": id, "includeTurns": false});
    let result = match rpc.call("thread/read", params.clone()).await {
        Ok(result) => result,
        Err(error) if error.is_active_writer(id) => {
            // A busy writer can deny access to legacy storage. Only its verified
            // owner can supply the detail, which we still cross-check against listing.
            let result = tokio::time::timeout(std::time::Duration::from_secs(20), async {
                let mut client = OperationalClient::connect(binary, source.clone()).await?;
                client.validate_server_home(&source.home)?;
                if !client.is_loaded(id).await? {
                    return Err(format!("The shared daemon does not own session {id}."));
                }
                client.call("thread/read", params).await
            })
            .await
            .map_err(|_| format!("Timed out reading the owner of session {id}."))??;
            *rpc = Rpc::start(binary, &source.home)
                .await
                .map_err(|e| e.to_string())?;
            result
        }
        Err(error) => return Err(error.to_string()),
    };
    let thread = result
        .get("thread")
        .filter(|t| t["id"].as_str() == Some(id))
        .ok_or_else(|| format!("Codex read returned a different session for {id}."))?;
    Ok(thread.clone())
}

struct Snapshot {
    rows: BTreeMap<String, Vec<(Value, bool)>>,
    children: BTreeMap<String, BTreeSet<String>>,
    rollouts: BTreeMap<String, Rollout>,
}

impl Snapshot {
    async fn load(rpc: &mut Rpc, home: &Path) -> Result<Self> {
        let home = home.to_path_buf();
        let rollouts = tokio::task::spawn_blocking(move || rollout_ids(&home))
            .await
            .map_err(|error| error.to_string())??;
        let mut children = BTreeMap::<_, BTreeSet<_>>::new();
        for (id, rollout) in &rollouts {
            if let Some(parent) = &rollout.parent {
                children
                    .entry(parent.clone())
                    .or_default()
                    .insert(id.clone());
            }
        }
        let mut snapshot = Self {
            rows: BTreeMap::new(),
            children,
            rollouts,
        };
        for (thread, archived) in page_threads(rpc, None, false).await? {
            let id = thread["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or("Missing saved session ID.")?
                .to_owned();
            let agent = subagent(&thread);
            for parent in [
                thread["attachedToThreadId"].as_str(),
                thread["parentThreadId"].as_str(),
                agent.as_ref().and_then(|s| s.parent_id.as_deref()),
            ]
            .into_iter()
            .flatten()
            {
                snapshot
                    .children
                    .entry(parent.into())
                    .or_default()
                    .insert(id.clone());
            }
            if snapshot.rows.insert(id, vec![(thread, archived)]).is_some() {
                return Err("Duplicate conversation in native inventory.".into());
            }
        }
        Ok(snapshot)
    }

    async fn children_of(&mut self, rpc: &mut Rpc, id: &str) -> Result<BTreeSet<String>> {
        let mut children = self.children.remove(id).unwrap_or_default();
        for (filter, attached) in [("parentThreadId", false), ("attachedToThreadId", true)] {
            for (thread, archived) in page_threads(rpc, Some((filter, id)), true).await? {
                if is_guardian(&thread) {
                    continue;
                }
                let (parent, relation) = lineage(&thread)?;
                if parent.as_deref() != Some(id)
                    || (attached && relation != Relation::Attached)
                    || (!attached
                        && thread["parentThreadId"].as_str() != Some(id)
                        && subagent(&thread).and_then(|s| s.parent_id).as_deref() != Some(id))
                {
                    return Err(format!("Codex did not honor its {filter} filter for {id}."));
                }
                let child = thread["id"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .ok_or("Missing child ID.")?
                    .to_owned();
                children.insert(child.clone());
                self.rows.entry(child).or_default().push((thread, archived));
            }
        }
        Ok(children)
    }

    async fn member(
        &self,
        binary: &Path,
        rpc: &mut Rpc,
        source: &SourceConfig,
        id: &str,
    ) -> Result<Option<Member>> {
        let detail = read_detail(binary, source, rpc, id).await?;
        if is_guardian(&detail) {
            return Ok(None);
        }
        let (parent, relation) = lineage(&detail)?;
        let rollout = self.rollouts.get(id);
        let archive = rollout.map(|r| r.archived);
        if let Some(saved_parent) = rollout.and_then(|r| r.parent.as_ref())
            && parent.as_ref() != Some(saved_parent)
        {
            return Err(format!("Saved and native parents disagree for {id}."));
        }
        let fallback;
        let rows: &[(Value, bool)] = if let Some(rows) = self.rows.get(id) {
            rows.as_slice()
        } else if archive.is_none() {
            fallback = [relocation::listed_with_parent(
                rpc,
                id,
                (relation == Relation::Attached)
                    .then_some(parent.as_deref())
                    .flatten()
                    .map(|id| ("attachedToThreadId", id)),
            )
            .await?];
            &fallback
        } else {
            &[]
        };
        verified_member(source, id, detail, parent, relation, archive, rows).map(Some)
    }
}

fn verified_member(
    source: &SourceConfig,
    id: &str,
    detail: Value,
    parent: Option<String>,
    relation: Relation,
    mut archive: Option<bool>,
    rows: &[(Value, bool)],
) -> Result<Member> {
    for (row, archived) in rows {
        let (listed_parent, listed_relation) = lineage(row)?;
        if archive.is_some_and(|state| state != *archived)
            || row["id"] != detail["id"]
            || row["createdAt"] != detail["createdAt"]
            || row["cwd"] != detail["cwd"]
            || listed_parent.is_some() && listed_parent != parent
            || listed_relation == Relation::Attached && relation != Relation::Attached
        {
            return Err(format!(
                "Saved identity, folder, archive state or parent changed for {id}. Review again."
            ));
        }
        archive = Some(*archived);
    }
    let session = CodexProvider::summary(source, detail, archive.ok_or("Unknown archive state.")?)
        .map_err(|error| error.to_string())?;
    let target = session
        .cwd
        .clone()
        .ok_or_else(|| format!("Session {id} has no saved folder."))?;
    Ok(Member {
        session,
        parent,
        relation,
        target,
        depth: 0,
    })
}

fn destination(
    member: &Member,
    from_parent: Option<(&Path, &Path)>,
    selected_target: &Path,
) -> Result<PathBuf> {
    let old = member.session.cwd.as_deref();
    let id = &member.session.key.native_id;
    let status = classify_folder(old);
    match status {
        FolderStatus::Available | FolderStatus::Unlinked => {}
        FolderStatus::Inaccessible { reason } => {
            return Err(format!("Session {id} has an inaccessible folder: {reason}"));
        }
        FolderStatus::Unknown => return Err(format!("Session {id} has an unknown folder.")),
    }
    let old = old.ok_or("Missing saved folder.")?;
    let target = match from_parent {
        None => selected_target,
        Some((parent_old, parent_target))
            if status == FolderStatus::Unlinked
                || old == parent_old
                || std::fs::canonicalize(old)
                    .ok()
                    .is_some_and(|path| Some(path) == std::fs::canonicalize(parent_old).ok()) =>
        {
            parent_target
        }
        Some(_) => old,
    };
    if classify_folder(Some(target)) != FolderStatus::Available {
        return Err(format!(
            "Destination for {id} is unavailable: {}",
            target.display()
        ));
    }
    Ok(target.to_path_buf())
}

/// The overview can omit native parent links for forks and attached side chats.
pub(crate) async fn has_parent(
    binary: &Path,
    source: &SourceConfig,
    selected: &SessionSummary,
) -> Result<bool> {
    let mut rpc = Rpc::start(binary, &source.home)
        .await
        .map_err(|e| e.to_string())?;
    let detail = read_detail(binary, source, &mut rpc, &selected.key.native_id).await;
    rpc.close().await;
    Ok(lineage(&detail?)?.0.is_some())
}

pub async fn current(binary: &Path, source: &SourceConfig, id: &str) -> Result<SessionSummary> {
    let mut rpc = Rpc::start(binary, &source.home)
        .await
        .map_err(|error| error.to_string())?;
    let result = async {
        let detail = read_detail(binary, source, &mut rpc, id).await?;
        if is_guardian(&detail) { return Err("Internal Guardian sessions cannot be relinked.".into()); }
        let (parent, relation) = lineage(&detail)?;
        let filters = match relation {
            Relation::Root => serde_json::json!({"sourceKinds": crate::providers::codex::SOURCE_KINDS}),
            Relation::Spawned => serde_json::json!({"parentThreadId": parent, "sourceKinds": crate::providers::codex::SOURCE_KINDS}),
            Relation::Attached => serde_json::json!({"attachedToThreadId": parent}),
        };
        if let Some(row) = relocation::find_listed(&mut rpc, id, &filters).await? {
            return Ok(verified_member(source, id, detail, parent, relation, None, &[row])?.session);
        }
        // Rollouts without visible messages can be absent from every list.
        let snapshot = Snapshot::load(&mut rpc, &source.home).await?;
        Ok(snapshot.member(binary, &mut rpc, source, id).await?
            .ok_or("Internal Guardian sessions cannot be relinked.")?.session)
    }
    .await;
    rpc.close().await;
    result
}

pub async fn parent_summary(
    binary: &Path,
    source: &SourceConfig,
    member: &Member,
) -> Result<SessionSummary> {
    current(
        binary,
        source,
        member
            .parent
            .as_deref()
            .ok_or("Session has no managed parent.")?,
    )
    .await
}

pub async fn discover(
    binary: &Path,
    source: &SourceConfig,
    selected: &SessionSummary,
    target: &Path,
) -> Result<Vec<Member>> {
    let mut rpc = Rpc::start(binary, &source.home)
        .await
        .map_err(|error| error.to_string())?;
    let result = async {
        let mut snapshot = Snapshot::load(&mut rpc, &source.home).await?;
        let mut root = snapshot
            .member(binary, &mut rpc, source, &selected.key.native_id)
            .await?
            .ok_or("Internal Guardian sessions cannot be relinked.")?;
        if root.session.key != selected.key
            || root.session.created_at != selected.created_at
            || root.session.cwd != selected.cwd
            || root.session.archived != selected.archived
        {
            return Err("Selected session changed. Refresh and review again.".into());
        }
        let mut visited = BTreeSet::from([selected.key.native_id.clone()]);
        let external_parent;
        let root_target = if let Some(parent) = &root.parent {
            visited.insert(parent.clone());
            external_parent = snapshot
                .member(binary, &mut rpc, source, parent)
                .await?
                .ok_or("Cannot use an internal Guardian session as a managed parent.")?;
            external_parent
                .session
                .cwd
                .as_deref()
                .ok_or("Parent folder is unknown.")?
        } else {
            target
        };
        root.target = destination(&root, None, root_target)?;
        let mut queue = VecDeque::from([root]);
        let mut ordered = Vec::new();
        while let Some(member) = queue.pop_front() {
            let id = &member.session.key.native_id;
            for child in snapshot.children_of(&mut rpc, id).await? {
                if !visited.insert(child.clone()) {
                    return Err(format!("Cycle or conflicting family ownership at {child}."));
                }
                let Some(mut next) = snapshot.member(binary, &mut rpc, source, &child).await?
                else {
                    continue;
                };
                if next.parent.as_ref() != Some(id) {
                    return Err(format!(
                        "Native parent changed for {child}. Review the family again."
                    ));
                }
                next.target = destination(
                    &next,
                    Some((
                        member
                            .session
                            .cwd
                            .as_deref()
                            .ok_or("Parent folder is unknown.")?,
                        &member.target,
                    )),
                    root_target,
                )?;
                next.depth = member.depth + 1;
                queue.push_back(next);
            }
            ordered.push(member);
        }
        Ok(ordered)
    }
    .await;
    rpc.close().await;
    result
}

pub async fn revalidate(binary: &Path, source: &SourceConfig, reviewed: &[Member]) -> Result<()> {
    let root = reviewed.first().ok_or("Empty family review.")?;
    let fresh = discover(binary, source, &root.session, &root.target).await?;
    let unchanged = fresh.len() == reviewed.len()
        && fresh.iter().zip(reviewed).all(|(now, before)| {
            now.session.key == before.session.key
                && now.session.created_at == before.session.created_at
                && now.session.cwd == before.session.cwd
                && now.session.archived == before.session.archived
                && now.parent == before.parent
                && now.relation == before.relation
                && now.target == before.target
                && now.depth == before.depth
        });
    if !unchanged {
        return Err("The saved family changed. Review the sessions and destinations again.".into());
    }
    Ok(())
}

/// Inventory for worktree closure. The browser intentionally omits some
/// agents. Union both archive partitions, rollout IDs and loaded IDs, then
/// resolve hidden records through Codex rather than trusting historic cwd.
pub(crate) async fn closure_members(
    binary: &Path,
    source: &SourceConfig,
    root: &Path,
    expected: &BTreeSet<String>,
) -> Result<Vec<Member>> {
    let mut rpc = Rpc::start(binary, &source.home)
        .await
        .map_err(|e| e.to_string())?;
    let result = async {
        let mut snapshot = Snapshot::load(&mut rpc, &source.home).await?;
        for (row, archived) in page_threads(&mut rpc, None, true).await? {
            let id = row["id"]
                .as_str()
                .ok_or("Missing indexed thread ID")?
                .to_owned();
            snapshot.rows.entry(id).or_default().push((row, archived));
        }
        let mut owner = OperationalClient::connect(binary, source.clone())
            .await
            .map_err(|e| {
                format!(
                    "Cannot verify loaded sessions in {}: {e}",
                    source.home.display()
                )
            })?;
        owner.validate_server_home(&source.home)?;
        let loaded = owner.closure_snapshot().await?;
        let mut ids: BTreeSet<_> = snapshot
            .rows
            .keys()
            .chain(snapshot.rollouts.keys())
            .chain(expected)
            .cloned()
            .collect();
        let mut live = BTreeMap::new();
        for (key, session) in loaded {
            let cwd = session
                .cwd
                .ok_or_else(|| format!("Loaded session {} has no directory.", key.native_id))?;
            if crate::move_worktree::contains(root, &cwd)? || expected.contains(&key.native_id) {
                if session.summary.is_none() {
                    return Err(format!(
                        "Loaded conversation {} is unsaved or unverifiable in {}.",
                        key.native_id,
                        cwd.display()
                    ));
                }
                ids.insert(key.native_id.clone());
            }
            live.insert(key.native_id, cwd);
        }
        let mut members = Vec::new();
        for id in ids {
            if !expected.contains(&id)
                && !live
                    .get(&id)
                    .map(|p| crate::move_worktree::contains(root, p))
                    .transpose()?
                    .unwrap_or(false)
                && let Some(rows) = snapshot.rows.get(&id)
            {
                let mut matched = false;
                for (row, _) in rows {
                    if is_guardian(row) {
                        continue;
                    }
                    let cwd = row["cwd"]
                        .as_str()
                        .ok_or_else(|| format!("Missing directory for {id}"))?;
                    matched |= crate::move_worktree::contains(root, Path::new(cwd))?;
                }
                if !matched {
                    continue;
                }
            }
            let Some(member) = snapshot
                .member(binary, &mut rpc, source, &id)
                .await
                .map_err(|e| format!("Cannot verify {id}: {e}"))?
            else {
                continue;
            };
            if live.get(&id).is_some_and(|p| p != &member.target) {
                return Err(format!("Loaded and saved directories disagree for {id}."));
            }
            if expected.contains(&id) || crate::move_worktree::contains(root, &member.target)? {
                members.push(member)
            }
        }
        Ok(members)
    }
    .await;
    rpc.close().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::SourceId;
    use serde_json::json;
    use std::fs;

    #[tokio::test]
    async fn native_inventory_checks_hidden_archived_nested_and_duplicate_relations() {
        let tmp = tempfile::tempdir().unwrap();
        let source = SourceConfig {
            id: SourceId("test".into()),
            home: tmp.path().into(),
        };
        let fake = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/app-server/worktree_discard_check.py");
        let old = tmp.path().join("old");
        let target = tmp.path().join("new");
        let independent = tmp.path().join("separate");
        let missing = tmp.path().join("missing");
        for path in [&old, &target, &independent] {
            fs::create_dir(path).unwrap();
        }
        let row = |n: u8, path: &Path| {
            json!({
                "id": format!("01900000-0000-7000-8000-{n:012}"),
                "cwd": path, "createdAt": n, "updatedAt": 100, "archived": false, "source": "cli"
            })
        };
        let root = row(1, &old);
        let mut child = row(2, &independent);
        child["parentThreadId"] = root["id"].clone();
        let mut side = row(3, &old);
        side["parentThreadId"] = root["id"].clone();
        side["attachedToThreadId"] = root["id"].clone();
        let mut guardian = row(5, &old);
        guardian["parentThreadId"] = root["id"].clone();
        guardian["source"] = json!({"subAgent":{"other":"guardian"}});
        let mut nested = row(4, &missing);
        nested["parentThreadId"] = child["id"].clone();
        nested["archived"] = json!(true);
        let archived = tmp.path().join("archived_sessions");
        fs::create_dir(&archived).unwrap();
        let nested_id = nested["id"].as_str().unwrap();
        fs::write(archived.join(format!("rollout-{nested_id}.jsonl")),
            format!("{}\n", json!({"type":"session_meta", "payload":{"id":nested_id,"parent_thread_id":child["id"]}}))).unwrap();
        let mut state = json!({"chats": {}, "unlisted_parent": nested_id});
        for row in [&root, &child, &side, &nested, &guardian] {
            state["chats"][row["id"].as_str().unwrap()] = row.clone();
        }
        let store = tmp.path().join("threads.json");
        fs::write(&store, state.to_string()).unwrap();
        let selected = CodexProvider::summary(&source, root.clone(), false).unwrap();
        let reviewed = discover(&fake, &source, &selected, &target).await.unwrap();
        let destinations: Vec<_> = reviewed
            .iter()
            .map(|m| (m.depth, m.relation, m.target.as_path()))
            .collect();
        assert_eq!(
            destinations,
            vec![
                (0, Relation::Root, target.as_path()),
                (1, Relation::Spawned, independent.as_path()),
                (1, Relation::Attached, target.as_path()),
                (2, Relation::Spawned, independent.as_path()),
            ]
        );
        assert!(reviewed[3].session.archived);
        let selected_child = discover(&fake, &source, &reviewed[1].session, &target)
            .await
            .unwrap();
        assert_eq!(selected_child.len(), 2);
        assert_eq!(selected_child[0].target, old);
        assert_eq!(selected_child[1].target, old);
        assert_eq!(
            parent_summary(&fake, &source, &selected_child[0])
                .await
                .unwrap(),
            selected
        );
        assert_eq!(
            discover(&fake, &source, &selected, &old).await.unwrap()[0].target,
            old
        );
        revalidate(&fake, &source, &reviewed).await.unwrap();
        state["chats"]
            .as_object_mut()
            .unwrap()
            .remove(side["id"].as_str().unwrap());
        fs::write(&store, state.to_string()).unwrap();
        assert!(
            revalidate(&fake, &source, &reviewed)
                .await
                .unwrap_err()
                .contains("family changed")
        );
        state["unsupported"] = json!(true);
        fs::write(&store, state.to_string()).unwrap();
        assert!(
            discover(&fake, &source, &selected, &target)
                .await
                .unwrap_err()
                .contains("filter")
        );
        state["unsupported"] = json!(false);
        state["chats"][child["id"].as_str().unwrap()]["cwd"] = json!(store);
        fs::write(&store, state.to_string()).unwrap();
        assert!(
            discover(&fake, &source, &selected, &target)
                .await
                .unwrap_err()
                .contains("inaccessible")
        );
    }

    #[test]
    fn conflicting_ownership_or_unknown_managed_parent_blocks_review() {
        assert!(
            lineage(&json!({"id":"child","parentThreadId":"one","attachedToThreadId":"two"}))
                .is_err()
        );
        assert!(lineage(&json!({"id":"child","parentThreadId":"child"})).is_err());
        assert!(lineage(&json!({"id":"child","source":"subAgentThreadSpawn"})).is_err());
        assert!(lineage(&json!({"id":"child","parentThreadId":"one","source":{"subAgent":{"threadSpawn":{"parentThreadId":"two"}}}})).is_err());
    }
    #[tokio::test]
    #[ignore = "Run with TRACR_RELINK_CODEX pointing to the installed Codex executable"]
    async fn real_codex_discovers_saved_side_chat() {
        let binary = PathBuf::from(std::env::var_os("TRACR_RELINK_CODEX").expect("Codex binary"));
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("codex");
        let target = tmp.path().join("destination");
        let old = tmp.path().join("project");
        for dir in [&home, &old, &target] {
            fs::create_dir(dir).unwrap();
        }
        let source = SourceConfig {
            id: SourceId("test".into()),
            home: home.clone(),
        };
        fs::write(
            home.join("config.toml"),
            r#"model_provider = "probe"
model = "probe"
[model_providers.probe]
name = "offline"
base_url = "http://127.0.0.1:1/v1"
wire_api = "responses"
requires_openai_auth = false
[analytics]
enabled = false
"#,
        )
        .unwrap();
        let mut server = Rpc::start(&binary, &home).await.unwrap();
        let root = server.call("thread/start", json!({"model":"probe", "modelProvider":"probe", "cwd":old, "approvalPolicy":"never", "sandbox":"read-only", "historyMode":"paginated"})).await.unwrap()["thread"].clone();
        server.call("thread/inject_items", json!({"threadId":root["id"], "items":[{"type":"message","role":"user","content":[{"type":"input_text","text":"Disposable inventory check"}]}]})).await.unwrap();
        let side = server
            .call(
                "thread/fork",
                json!({"threadId":root["id"],"attachToSource":true,"excludeTurns":true}),
            )
            .await
            .unwrap()["thread"]
            .clone();
        server.close().await;
        let selected = current(&binary, &source, root["id"].as_str().unwrap())
            .await
            .unwrap();
        let review = discover(&binary, &source, &selected, &target)
            .await
            .unwrap();
        assert_eq!(review.len(), 2);
        assert_eq!(
            review[1].session.key.native_id,
            side["id"].as_str().unwrap()
        );
        assert_eq!(review[1].relation, Relation::Attached);
        assert_eq!(review[1].target, target);
        let direct = discover(&binary, &source, &review[1].session, &target)
            .await
            .unwrap();
        assert_eq!(direct.len(), 1);
        assert_eq!(direct[0].target, old);
        revalidate(&binary, &source, &review).await.unwrap();
        let mut server = Rpc::start(&binary, &home).await.unwrap();
        server
            .call("thread/archive", json!({"threadId": side["id"]}))
            .await
            .unwrap();
        server.close().await;
        let archived_review = discover(&binary, &source, &selected, &target)
            .await
            .unwrap();
        assert_eq!(archived_review.len(), 2);
        assert!(archived_review[1].session.archived);
        assert!(revalidate(&binary, &source, &review).await.is_err());
    }
}
