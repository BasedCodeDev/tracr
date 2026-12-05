//! Read-only Git status and per-file patches for a checkout.

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Extent {
    Lines(u64, u64),
    Binary,
    Repository,
    Unavailable,
}

#[derive(Debug)]
pub(crate) struct File {
    pub path: PathBuf,
    pub patches: Vec<Entry>,
    pub extent: Extent,
}

pub(crate) async fn read(root: &Path) -> Result<Vec<File>, String> {
    use futures_util::{StreamExt, stream};

    let status = crate::worktree_status::read_porcelain(root).await?;
    let mut files = BTreeMap::<PathBuf, Vec<Entry>>::new();
    crate::worktree_status::visit_status(&status, |record| {
        let path = status_path(record.path)?;
        let patches = files.entry(path.clone()).or_default();
        let groups: &[_] = if (record.index, record.worktree) == (b'?', b'?') {
            &[(Group::Untracked, b'?')]
        } else {
            &[
                (Group::Staged, record.index),
                (Group::Unstaged, record.worktree),
            ]
        };
        for &(group, status) in groups {
            if status == b' ' {
                continue;
            }
            let source = record
                .source
                .filter(|_| matches!(status, b'R' | b'C'))
                .map(status_path)
                .transpose()?;
            patches.push(Entry {
                path: path.clone(),
                group,
                source,
                status,
            });
        }
        Ok(())
    })?;
    if files.is_empty() {
        return Ok(Vec::new());
    }

    // Compare tracked paths in one pass. Keep status as the source of rows:
    // staged and unstaged changes can cancel out in this comparison.
    let head = crate::git::head(root).await?.oid;
    let stats = match &head {
        Some(oid) => tracked_stats(root, oid).await.ok(),
        None => Some(BTreeMap::new()),
    };
    // Bound the additional Git processes for untracked and exceptional paths.
    let stats = stats.as_ref();
    let head = head.as_deref();
    Ok(stream::iter(files)
        .map(|(path, mut patches)| async move {
            patches.sort_by_key(|entry| entry.group);
            let extent = file_extent(root, head, &path, &patches, stats)
                .await
                .unwrap_or(Extent::Unavailable);
            File {
                path,
                patches,
                extent,
            }
        })
        .buffered(4)
        .collect()
        .await)
}

/// List one level of the ignored tree. Git reports matching directories as a
/// unit, but reports matching descendants separately in mixed directories.
pub(crate) async fn ignored_children(
    root: &Path,
    directory: &Path,
) -> Result<Vec<(PathBuf, bool)>, String> {
    let mut absolute = root.to_owned();
    for component in directory.components() {
        let std::path::Component::Normal(name) = component else {
            return Err("Invalid ignored directory".into());
        };
        if name == ".git" {
            return Err("Invalid ignored directory".into());
        }
        absolute.push(name);
        let metadata = absolute.symlink_metadata().map_err(|e| e.to_string())?;
        if !metadata.is_dir() {
            return Err("Ignored path is no longer a directory".into());
        }
    }

    // --no-renames guarantees one NUL-delimited record per path, including
    // tracked changes. Only !! records belong in this inventory.
    let mut args = [
        "--literal-pathspecs",
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "--ignored=matching",
        "--untracked-files=normal",
        "--ignore-submodules=all",
        "--",
    ]
    .map(OsStr::new)
    .to_vec();
    if !directory.as_os_str().is_empty() {
        args.push(directory.as_os_str());
    }
    let status = crate::git::read_diff(root, &args, false).await?;
    let mut children = BTreeMap::new();
    for record in status.split(|&byte| byte == 0) {
        let Some(bytes) = record.strip_prefix(b"!! ") else {
            continue;
        };
        let path = status_path(bytes)?;
        if bytes.ends_with(b"/") && directory.starts_with(&path) {
            // Git confirmed the entire subtree is ignored, with no indexed
            // exceptions. Open only the requested level, treating links as leaves.
            for entry in absolute.read_dir().map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                if entry.file_name() != ".git" {
                    let kind = entry.file_type().map_err(|e| e.to_string())?;
                    children.insert(directory.join(entry.file_name()), kind.is_dir());
                }
            }
            break;
        }
        if let Ok(relative) = path.strip_prefix(directory) {
            let mut parts = relative.iter();
            if let Some(name) = parts.next() {
                let is_dir = parts.next().is_some() || bytes.ends_with(b"/");
                children.insert(directory.join(name), is_dir);
            }
        }
    }
    Ok(children.into_iter().collect())
}

async fn tracked_stats(root: &Path, head: &str) -> Result<BTreeMap<PathBuf, Extent>, String> {
    let mut stats = BTreeMap::new();
    let output = crate::git::read(
        root,
        &[
            "diff",
            "--numstat",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-relative",
            "--ignore-submodules=none",
            head,
            "--",
        ],
    )
    .await?;
    for record in output
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let (extent, path) = numstat(record)?;
        stats.insert(status_path(path)?, extent);
    }
    Ok(stats)
}

fn numstat(record: &[u8]) -> Result<(Extent, &[u8]), String> {
    let mut fields = record.splitn(3, |byte| *byte == b'\t');
    let error = "Invalid Git numstat output";
    let added = fields.next().ok_or(error)?;
    let deleted = fields.next().ok_or(error)?;
    let path = fields.next().ok_or(error)?;
    let count = |bytes| {
        std::str::from_utf8(bytes)
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or(error)
    };
    let extent = match (added, deleted) {
        (b"-", b"-") => Extent::Binary,
        _ => Extent::Lines(count(added)?, count(deleted)?),
    };
    Ok((extent, path))
}

async fn file_extent(
    root: &Path,
    head: Option<&str>,
    path: &Path,
    patches: &[Entry],
    stats: Option<&BTreeMap<PathBuf, Extent>>,
) -> Result<Extent, String> {
    let source = patches.iter().find_map(|entry| entry.source.as_deref());
    let untracked = patches.iter().any(|entry| entry.group == Group::Untracked);
    // If one unreadable path prevented the bulk diff, retry tracked paths
    // individually so the other rows still have meaningful counts.
    let tracked = if let Some(stats) = stats {
        stats.get(source.unwrap_or(path)).copied()
    } else if let Some(head) = head {
        single_numstat(root, OsStr::new(head), source.unwrap_or(path), false).await?
    } else {
        None
    };
    if !untracked
        && source.is_none()
        && let Some(extent) = tracked
    {
        return Ok(extent);
    }
    let metadata = match std::fs::symlink_metadata(root.join(path)) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(tracked.unwrap_or(if untracked {
                Extent::Unavailable
            } else {
                Extent::Lines(0, 0)
            }));
        }
        Err(error) => return Err(error.to_string()),
    };
    if metadata.is_dir() {
        return Ok(Extent::Repository);
    }
    // Compare a rename against its original blob even if subsequent edits
    // take it below Git's rename threshold. A cached removal followed by ??
    // also needs a direct comparison to the original HEAD blob.
    if let Some(head) = head
        && (source.is_some() || (untracked && patches.len() > 1))
    {
        let mut blob = OsString::from(format!("{head}:"));
        blob.push(source.unwrap_or(path));
        let output = single_numstat(root, &blob, path, false).await?;
        if let Some(extent) = output {
            return Ok(extent);
        }
    }

    // An unchanged binary blob (including a pure rename) has no diff record.
    // Asking Git to compare against empty content preserves Git attributes and
    // binary detection. Only genuinely new paths use the resulting line count.
    let from_empty = single_numstat(root, OsStr::new("/dev/null"), path, true)
        .await?
        .unwrap_or(Extent::Lines(0, 0));
    if from_empty == Extent::Binary || head.is_none() || (untracked && patches.len() == 1) {
        Ok(from_empty)
    } else {
        Ok(Extent::Lines(0, 0))
    }
}

async fn single_numstat(
    root: &Path,
    base: &OsStr,
    path: &Path,
    no_index: bool,
) -> Result<Option<Extent>, String> {
    let mut args = [
        "--literal-pathspecs",
        "diff",
        "--numstat",
        "-z",
        "--no-ext-diff",
        "--no-textconv",
        "--no-relative",
    ]
    .map(OsStr::new)
    .to_vec();
    if no_index {
        args.extend([OsStr::new("--no-index"), OsStr::new("--"), base]);
    } else {
        args.extend([base, OsStr::new("--")]);
    }
    args.push(path.as_os_str());
    let output = crate::git::read_diff(root, &args, no_index).await?;
    output
        .split(|byte| *byte == 0)
        .next()
        .filter(|row| !row.is_empty())
        .map(|row| numstat(row).map(|(extent, _)| extent))
        .transpose()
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
        Group::Staged => args.push(OsStr::new("--cached")),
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
        assert_eq!(entries.len(), 5);
        let entry = |group, path: &str| {
            entries
                .iter()
                .flat_map(|file| &file.patches)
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

    #[tokio::test]
    async fn overview_orders_distinct_paths_and_compares_the_worktree_to_head() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        git(root, &["init", "-qb", "main"]);
        for dir in ["one", "two"] {
            std::fs::create_dir(root.join(dir)).unwrap();
        }
        for path in ["one/name", "two/name", "cached"] {
            std::fs::write(root.join(path), "base\n").unwrap();
        }
        std::fs::write(root.join("old-name"), "original name\n").unwrap();
        std::fs::write(root.join("binary"), [0, 1, 2]).unwrap();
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
                "Base",
            ],
        );
        git(root, &["mv", "old-name", "new-name"]);
        std::fs::write(root.join("one/name"), "staged\n").unwrap();
        git(root, &["add", "one/name"]);
        std::fs::write(root.join("one/name"), "base\n").unwrap();
        std::fs::write(root.join("two/name"), "worktree\n").unwrap();
        std::fs::write(root.join("new-text"), "line\n".repeat(24)).unwrap();
        std::fs::write(root.join("binary"), [0, 2, 3]).unwrap();
        git(root, &["rm", "--cached", "cached"]);
        let files = read(root).await.unwrap();
        let paths = |files: &[File]| files.iter().map(|f| f.path.clone()).collect::<Vec<_>>();
        assert_eq!(
            paths(&files),
            [
                "binary", "cached", "new-name", "new-text", "one/name", "two/name"
            ]
            .map(PathBuf::from)
        );
        assert_eq!(files[0].extent, Extent::Binary);
        assert_eq!(files[1].extent, Extent::Lines(0, 0));
        assert_eq!(
            files[1].patches.iter().map(|p| p.group).collect::<Vec<_>>(),
            [Group::Staged, Group::Untracked]
        );
        assert_eq!(
            files[2].patches[0].source.as_deref(),
            Some(Path::new("old-name"))
        );
        assert_eq!(files[2].extent, Extent::Lines(0, 0));
        assert_eq!(files[3].extent, Extent::Lines(24, 0));
        assert_eq!(files[4].extent, Extent::Lines(0, 0));
        assert_eq!(
            files[4].patches.iter().map(|p| p.group).collect::<Vec<_>>(),
            [Group::Staged, Group::Unstaged]
        );
        assert_eq!(files[5].extent, Extent::Lines(1, 1));

        std::fs::write(root.join("cached"), "recreated\n").unwrap();
        std::fs::write(root.join("new-name"), "rewrite\nentirely\n").unwrap();
        std::fs::write(root.join("two/name"), "more\n".repeat(20)).unwrap();
        let revised = read(root).await.unwrap();
        assert_eq!(paths(&files), paths(&revised));
        assert_eq!(revised[1].extent, Extent::Lines(1, 1));
        assert_eq!(revised[2].extent, Extent::Lines(2, 1));
        assert_eq!(revised[5].extent, Extent::Lines(20, 1));
    }

    #[tokio::test]
    async fn ignored_inventory_expands_whole_and_mixed_directories() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        git(root, &["init", "-qb", "main"]);
        for dir in [
            "build/deep/.git",
            "mixed/deep",
            "except/tracked",
            "except/ignored",
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(
            root.join(".gitignore"),
            "build/\n*.log\n!keep.log\nexcept/\n",
        )
        .unwrap();
        std::fs::write(root.join(".git/info/exclude"), "/local\n").unwrap();
        for file in [
            "build/deep/.git/private",
            "build/deep/item",
            "mixed/deep/private.log",
            "mixed/deep/keep.log",
            "mixed/visible",
            "except/tracked/keep",
            "except/tracked/junk",
            "except/ignored/item",
            "local",
        ] {
            std::fs::write(root.join(file), "").unwrap();
        }
        git(root, &["add", "-f", "except/tracked/keep"]);
        let cases: &[(&str, &[(&str, bool)])] = &[
            (
                "",
                &[
                    ("build", true),
                    ("except", true),
                    ("local", false),
                    ("mixed", true),
                ],
            ),
            ("build", &[("build/deep", true)]),
            ("build/deep", &[("build/deep/item", false)]),
            (
                "except",
                &[("except/ignored", true), ("except/tracked", true)],
            ),
            ("except/tracked", &[("except/tracked/junk", false)]),
            ("mixed", &[("mixed/deep", true)]),
            ("mixed/deep", &[("mixed/deep/private.log", false)]),
        ];
        for (dir, expected) in cases {
            let children = ignored_children(root, Path::new(dir)).await.unwrap();
            assert_eq!(
                children,
                expected
                    .iter()
                    .map(|(path, dir)| (PathBuf::from(path), *dir))
                    .collect::<Vec<_>>(),
                "directory {dir:?}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ignored_inventory_keeps_symlinks_as_leaves() {
        use std::os::unix::ffi::OsStrExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        git(root, &["init", "-qb", "main"]);
        std::fs::write(root.join(".gitignore"), "build/\n").unwrap();
        std::fs::create_dir(root.join("build")).unwrap();
        let link = Path::new("build").join(OsStr::from_bytes(b":(glob)\xff"));
        std::os::unix::fs::symlink(root, root.join(&link)).unwrap();
        assert_eq!(
            ignored_children(root, Path::new("build")).await.unwrap(),
            [(link.clone(), false)]
        );
        assert!(ignored_children(root, &link).await.is_err());
        assert!(ignored_children(root, &link.join("build")).await.is_err());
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
        let patch = diff(temp.path(), &entries[0].patches[0]).await.unwrap();
        assert!(patch.contains("+untracked bytes\n"), "{patch}");
    }
}
