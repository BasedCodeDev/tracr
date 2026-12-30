//! Worktree closeout uses the same locked family transactions as move-session.
//! Each family is its own durable checkpoint. A retry rediscovers remaining roots.
use crate::{
    config::SourceConfig,
    domain::SessionKey,
    family_inventory::{self, Member},
    family_relink,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
    time::Duration,
};

fn resolve(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!(
            "Expected an absolute directory without ..: {}",
            path.display()
        ));
    }
    match fs::canonicalize(path) {
        Ok(p) if p.is_dir() => Ok(p),
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && fs::symlink_metadata(path)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            let parent = path.parent().ok_or("Missing filesystem root")?;
            Ok(resolve(parent)?.join(path.file_name().ok_or("Missing directory name")?))
        }
        _ => Err(format!("Cannot resolve directory {}.", path.display())),
    }
}

pub(crate) fn contains(root: &Path, path: &Path) -> Result<bool, String> {
    Ok(resolve(path)?.starts_with(root))
}

type Inventory = BTreeMap<SessionKey, Member>;
async fn inventory(
    binary: &Path,
    sources: &[SourceConfig],
    root: &Path,
    expected: &Inventory,
) -> Result<Inventory, String> {
    if sources.is_empty() {
        return Err("No configured Codex sources.".into());
    }
    let mut found = Inventory::new();
    for source in sources {
        let ids = expected
            .keys()
            .filter(|k| k.source_id == source.id)
            .map(|k| k.native_id.clone())
            .collect();
        let members = tokio::time::timeout(
            Duration::from_secs(180),
            family_inventory::closure_members(binary, source, root, &ids),
        )
        .await
        .map_err(|_| format!("Inventory timed out for {}.", source.home.display()))??;
        for member in members {
            if found.insert(member.session.key.clone(), member).is_some() {
                return Err("Duplicate session identity in closure inventory.".into());
            }
        }
    }
    Ok(found)
}

fn roots(all: &Inventory, current: Option<&str>) -> Result<Vec<SessionKey>, String> {
    let mut roots = BTreeMap::new();
    for key in all.keys() {
        let mut root = key.clone();
        let mut seen = BTreeSet::new();
        while let Some(parent) = &all[&root].parent {
            if !seen.insert(root.clone()) {
                return Err(format!("Cycle in conversation family {}", key.native_id));
            }
            let mut next = root.clone();
            next.native_id = parent.clone();
            if !all.contains_key(&next) {
                break;
            }
            root = next;
        }
        *roots.entry(root).or_insert(false) |= Some(key.native_id.as_str()) == current;
    }
    let mut ordered: Vec<_> = roots.into_iter().collect();
    ordered.sort_by_key(|(_, last)| *last);
    Ok(ordered.into_iter().map(|(k, _)| k).collect())
}

fn verify(before: &Inventory, after: &Inventory, target: &Path) -> Result<(), String> {
    if before.keys().ne(after.keys()) {
        return Err("Session inventory changed during closeout. Refresh the preview.".into());
    }
    for (key, member) in before {
        let now = &after[key];
        if now.session.cwd.as_deref() != Some(target)
            || now.session.archived != member.session.archived
            || now.parent != member.parent
            || now.relation != member.relation
        {
            return Err(format!(
                "Destination, family or archive readback failed for {}.",
                key.native_id
            ));
        }
    }
    Ok(())
}

pub async fn run(
    binary: &Path,
    sources: &[SourceConfig],
    state: &Path,
    from: &Path,
    to: &Path,
    dry_run: bool,
) -> Value {
    let mut report = json!({"schema_version":1,"status":"error","complete":false,"from":from,"destination":to,"dry_run":dry_run,"families":[],"completed":[],"error":null});
    let result = perform(binary, sources, state, from, to, dry_run, &mut report).await;

    if let Err(e) = result {
        report["error"] = json!(e);
        report["recovery"] = crate::move_session::recovery::hint(state).unwrap_or(Value::Null);
    }
    report
}

async fn perform(
    binary: &Path,
    sources: &[SourceConfig],
    state: &Path,
    from: &Path,
    to: &Path,
    dry_run: bool,
    report: &mut Value,
) -> Result<(), String> {
    let root = resolve(from)?;
    let target = crate::relocation::accessible_destination(to)?;
    if target.starts_with(&root) {
        return Err("Choose a destination outside the source subtree.".into());
    }
    report["from"] = json!(root);
    report["destination"] = json!(target);
    report["reason"] = json!("inventory_incomplete");
    let before = inventory(binary, sources, &root, &Inventory::new()).await?;
    report["sessions"] = json!(before.values().collect::<Vec<_>>());
    report["complete"] = json!(true);
    report["reason"] = json!("operation_conflict");
    family_relink::check_tree(state, &root)?;
    family_relink::check_paths(state, &root, &target)?;
    let current = std::env::var("CODEX_THREAD_ID").ok();
    let mut plans = vec![];
    let mut covered = BTreeSet::new();
    for key in roots(&before, current.as_deref())? {
        report["session"] = json!(key);
        report["reason"] = json!("family_preview_failed");
        let source = sources
            .iter()
            .find(|s| s.id == key.source_id)
            .ok_or("Missing source")?;
        let mut plan = family_relink::preview_scoped(
            binary,
            source,
            state,
            &before[&key].session,
            &target,
            Some(&root),
        )
        .await?;
        let live = current.as_ref() == Some(&key.native_id);
        let blockers = plan.check_cli(live, true, true, None)?;
        report["families"].as_array_mut().unwrap().push(json!({
            "root":key, "operation":plan.progress(), "review":plan.session_review(),
            "clients":plan.processes.cli_description()
        }));
        if blockers.is_some() {
            report["reason"] = json!("child_active");
            return Err(format!(
                "Active descendants of {} require individual review. Finish their work before retrying.",
                key.native_id
            ));
        }
        for member in plan.members() {
            let k = &member.session.key;
            if let Some(old) = before.get(k) {
                if member.target != target
                    || member.session.cwd != old.session.cwd
                    || member.session.created_at != old.session.created_at
                    || member.session.archived != old.session.archived
                    || !covered.insert(k.clone())
                {
                    return Err(format!(
                        "Overlapping or changed family or destination for {}. Review the parent and child directories.",
                        k.native_id
                    ));
                }
            } else if member.session.cwd.as_ref() != Some(&member.target) {
                return Err(format!(
                    "Moving {} would affect a conversation outside the source subtree.",
                    k.native_id
                ));
            }
        }
        plans.push((source, plan));
    }
    if covered.len() != before.len() {
        return Err("Unaccounted conversation in family preview.".into());
    }
    if !dry_run {
        for (source, mut plan) in plans {
            let key = plan.selected().key.clone();
            report["session"] = json!(key);
            report["operation_id"] = json!(plan.operation_id());
            report["reason"] = json!("family_move_failed");
            plan.check_cli(current.as_ref() == Some(&key.native_id), true, false, None)?;
            family_relink::execute(binary, source, state, plan, false).await?;
            report["completed"].as_array_mut().unwrap().push(json!(key));
        }
        report["reason"] = json!("readback_failed");
        report["complete"] = json!(false);
        let _guard = crate::folder_move::lock_for_family(state)?;
        if resolve(from)? != root || crate::relocation::accessible_destination(to)? != target {
            return Err("Source or destination changed before verification.".into());
        }
        let after = inventory(binary, sources, &root, &before).await?;
        verify(&before, &after, &target)?;
        family_relink::check_tree(state, &root)?;
        report["complete"] = json!(true);
    }
    report["status"] = json!(if dry_run {
        "preview"
    } else if before.is_empty() {
        "already_at_destination"
    } else {
        "moved"
    });
    for name in ["reason", "session", "operation_id"] {
        report.as_object_mut().unwrap().remove(name);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_sources_and_component_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("town");
        assert!(contains(&root, &root.join("deleted/deeper")).unwrap());
        assert!(!contains(&root, &root.with_file_name("town-2")).unwrap());
        assert!(contains(&root, &root.join("../escape")).is_err());
        #[cfg(unix)]
        {
            fs::create_dir(&root).unwrap();
            std::os::unix::fs::symlink(dir.path(), root.join("escape")).unwrap();
            assert!(!contains(&root, &root.join("escape")).unwrap());
        }
    }

    #[test]
    fn hidden_nested_agent_moves_with_current_family_last_and_requires_readback() {
        let mut all = Inventory::new();
        for (id, parent) in [("a", None), ("b", Some("a")), ("c", Some("b")), ("d", None)] {
            let member:Member=serde_json::from_value(json!({
                "session":{"key":{"provider":"codex","source_id":"test","native_id":id},"title":id,"cwd":"/new","created_at":1,"updated_at":2,"archived":id=="b"},
                "parent":parent,"relation":if parent.is_some(){"Spawned"}else{"Root"},"target":"/new","depth":0
            })).unwrap();
            all.insert(member.session.key.clone(), member);
        }
        let order = roots(&all, Some("c")).unwrap();
        assert_eq!(
            order
                .iter()
                .map(|k| k.native_id.as_str())
                .collect::<Vec<_>>(),
            ["d", "a"]
        );
        let mut after = all.clone();
        verify(&all, &after, Path::new("/new")).unwrap();
        after.get_mut(&order[0]).unwrap().session.archived = true;
        assert!(verify(&all, &after, Path::new("/new")).is_err());
        after.remove(&order[0]);
        assert!(verify(&all, &after, Path::new("/new")).is_err());
        all.get_mut(&order[1]).unwrap().parent = Some("c".into());
        assert!(roots(&all, None).is_err());
    }
}
