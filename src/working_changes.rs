//! Read-only Git status and per-file patches for a checkout.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Group {
    Staged,
    Unstaged,
    Untracked,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Entry {
    pub path: PathBuf,
    pub group: Group,
    pub source: Option<PathBuf>,
    status: u8,
}

pub(crate) async fn read(root: &Path) -> Result<Vec<Entry>, String> {
    let status = crate::worktree_status::read_porcelain(root).await?;
    let mut entries = Vec::new();
    crate::worktree_status::visit_status(&status, |record| {
        let path = status_path(record.path)?;
        if (record.index, record.worktree) == (b'?', b'?') {
            entries.push(Entry {
                path,
                group: Group::Untracked,
                source: None,
                status: b'?',
            });
        } else {
            for (group, status) in [
                (Group::Staged, record.index),
                (Group::Unstaged, record.worktree),
            ] {
                if status == b' ' {
                    continue;
                }
                let source = record
                    .source
                    .filter(|_| matches!(status, b'R' | b'C'))
                    .map(status_path)
                    .transpose()?;
                entries.push(Entry {
                    path: path.clone(),
                    group,
                    source,
                    status,
                });
            }
        }
        Ok(())
    })?;
    entries.sort_by(|a, b| (a.group, &a.path).cmp(&(b.group, &b.path)));
    Ok(entries)
}

fn status_path(bytes: &[u8]) -> Result<PathBuf, String> {
    let path = crate::git::path_bytes(bytes);
    if path
        .components()
        .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Err("Invalid Git status path".into());
    }
    Ok(path)
}

pub(crate) async fn diff(root: &Path, entry: &Entry) -> Result<String, String> {
    let mut args = vec![
        OsStr::new("--literal-pathspecs"),
        OsStr::new("diff"),
        OsStr::new("--patch"),
        OsStr::new("--no-color"),
        OsStr::new("--no-ext-diff"),
        OsStr::new("--no-textconv"),
        OsStr::new("--no-relative"),
        OsStr::new("--ignore-submodules=none"),
        OsStr::new("--submodule=short"),
    ];
    match entry.group {
        Group::Staged => args.extend([OsStr::new("--cached"), OsStr::new("HEAD")]),
        Group::Unstaged => {}
        Group::Untracked => args.push(OsStr::new("--no-index")),
    }
    args.push(OsStr::new(match entry.status {
        b'R' => "--find-renames",
        b'C' => "--find-copies-harder",
        _ => "--no-renames",
    }));
    args.push(OsStr::new("--"));
    if entry.group == Group::Untracked {
        args.push(OsStr::new("/dev/null"));
    }
    if let Some(source) = &entry.source {
        args.push(source.as_os_str());
    }
    args.push(entry.path.as_os_str());

    let patch = crate::git::read_diff(root, &args, entry.group == Group::Untracked).await?;
    let patch = String::from_utf8_lossy(&patch);
    Ok(patch
        .split_inclusive('\n')
        .map(|line| match line.strip_suffix('\n') {
            Some(line) => crate::browser::safe_text(line) + "\n",
            None => crate::browser::safe_text(line),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(root: &Path, args: &[&str]) {
        let result = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[tokio::test]
    async fn groups_and_reads_actual_changes_in_the_checkout() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        git(root, &["init", "-qb", "main"]);
        std::fs::write(root.join(".gitignore"), "ignored\n").unwrap();
        std::fs::write(root.join(".gitattributes"), "*.txt diff=test\n").unwrap();
        git(
            root,
            &["config", "diff.external", "missing-test-diff-driver"],
        );
        git(
            root,
            &["config", "diff.test.textconv", "missing-test-textconv"],
        );
        std::fs::write(root.join("notes[1].txt"), "from HEAD\n").unwrap();
        std::fs::write(root.join("notes1.txt"), "lookalike HEAD\n").unwrap();
        std::fs::write(root.join("old name"), "rename me\n").unwrap();
        git(root, &["add", "."]);
        git(
            root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                "Initial",
            ],
        );

        std::fs::write(root.join("notes[1].txt"), "in index\n").unwrap();
        git(root, &["--literal-pathspecs", "add", "--", "notes[1].txt"]);
        git(root, &["mv", "old name", "new name"]);
        std::fs::write(root.join("notes[1].txt"), "in worktree\n").unwrap();
        std::fs::write(root.join("notes1.txt"), "lookalike worktree\n").unwrap();
        std::fs::write(root.join("new notes"), "untracked\n").unwrap();
        std::fs::write(root.join("new binary"), [0, 1]).unwrap();
        std::fs::write(root.join("ignored"), "ignore me\n").unwrap();

        let entries = read(root).await.unwrap();
        assert_eq!(entries.len(), 6);
        let entry = |group, path: &str| {
            entries
                .iter()
                .find(|entry| entry.group == group && entry.path == Path::new(path))
                .unwrap()
        };
        let staged = diff(root, entry(Group::Staged, "notes[1].txt"))
            .await
            .unwrap();
        assert!(staged.contains("-from HEAD\n+in index\n"), "{staged}");
        let unstaged = diff(root, entry(Group::Unstaged, "notes[1].txt"))
            .await
            .unwrap();
        assert!(unstaged.contains("-in index\n+in worktree\n"), "{unstaged}");
        assert!(!unstaged.contains("lookalike"), "{unstaged}");
        let rename = diff(root, entry(Group::Staged, "new name")).await.unwrap();
        assert!(rename.contains("rename from old name\n"), "{rename}");
        assert!(rename.contains("rename to new name\n"), "{rename}");
        let untracked = entry(Group::Untracked, "new notes");
        let patch = diff(root, untracked).await.unwrap();
        assert!(patch.contains("+untracked\n"), "{patch}");
        let binary = diff(root, entry(Group::Untracked, "new binary"))
            .await
            .unwrap();
        assert!(binary.contains("Binary files"), "{binary}");

        std::fs::remove_file(root.join("new notes")).unwrap();
        assert!(diff(root, untracked).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_utf8_status_paths_can_be_passed_back_to_git() {
        use std::os::unix::ffi::OsStrExt;

        let temp = tempfile::tempdir().unwrap();
        git(temp.path(), &["init", "-qb", "main"]);
        let name = OsStr::from_bytes(b":(glob)\xff");
        std::fs::write(temp.path().join(name), "untracked bytes\n").unwrap();
        let entries = read(temp.path()).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path.as_os_str(), name);
        let patch = diff(temp.path(), &entries[0]).await.unwrap();
        assert!(patch.contains("+untracked bytes\n"), "{patch}");
    }
}
