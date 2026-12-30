//! Read-only Git discovery and graph access. Commands never invoke a shell.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

/// Display prefix shared by linked-worktree folders and local branch labels.
pub const WORKTREE_MARKER: &str = "◇ ";

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum BranchStatus {
    Open,
    Default,
    Merged,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub branch_status: Option<BranchStatus>,
    pub bare: bool,
    pub locked: bool,
    pub prunable: bool,
}
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct Repository {
    pub remote_name: Option<String>,
    pub common_dir: PathBuf,
    pub git_dir: PathBuf,
    pub worktrees: Vec<Worktree>,
}
/// Reflog identity and displayed ancestry; storage parents never reach the graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stash {
    pub selectors: Vec<String>,
    pub base: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitRecord {
    pub stash: Option<Stash>,
    pub oid: String,
    pub parents: Vec<String>,
    pub subject: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphRow {
    pub stash: Option<Stash>,
    pub graph: String,
    pub graph_spans: Vec<GraphSpan>,
    pub oid: Option<String>,
    /// Displayed parents, including IDs outside the loaded prefix. Stashes use only their base.
    pub parents: Vec<String>,
    pub subject: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphSpan {
    pub text: String,
    pub color: Option<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RefKind {
    Local,
    Remote,
    SymbolicLocal,
    SymbolicRemote,
    Tag,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RefLabel {
    pub kind: RefKind,
    pub name: String,
}

impl RefLabel {
    pub(crate) fn is_branch(&self) -> bool {
        matches!(self.kind, RefKind::Local | RefKind::Remote)
    }

    pub(crate) fn branch_display_order(&self) -> u8 {
        match (&self.kind, self.name.as_str()) {
            (RefKind::Local, "master") => 2,
            (RefKind::Local, "main") => 1,
            _ => 0,
        }
    }
}

pub type References = std::collections::BTreeMap<String, Vec<RefLabel>>;
pub fn parse_references(bytes: &[u8]) -> Result<References, String> {
    parse_references_with_branch_metadata(bytes, b"", crate::browser::safe_text)
}

fn parse_references_with_branch_metadata(
    bytes: &[u8],
    branch_metadata: &[u8],
    label_name: impl Fn(&str) -> String,
) -> Result<References, String> {
    fn valid_oid(oid: &str) -> bool {
        [40, 64].contains(&oid.len()) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
    }

    let mut refs = std::collections::BTreeMap::new();
    let mut peeled = std::collections::BTreeMap::new();
    for line in String::from_utf8_lossy(bytes).lines() {
        let (oid, name) = line.split_once(' ').ok_or("Malformed Git reference")?;
        if !valid_oid(oid) {
            return Err("Invalid reference object ID".into());
        }
        if let Some(name) = name.strip_suffix("^{}") {
            peeled.insert(name.to_owned(), oid.to_owned());
        } else {
            refs.insert(name.to_owned(), (oid.to_owned(), false));
        }
    }
    for line in String::from_utf8_lossy(branch_metadata).lines() {
        let (oid, fields) = line.split_once('\t').ok_or("Malformed Git branch")?;
        let (name, target) = fields.split_once('\t').ok_or("Malformed Git branch")?;
        if !valid_oid(oid) {
            return Err("Invalid reference object ID".into());
        }
        refs.insert(name.to_owned(), (oid.to_owned(), !target.is_empty()));
    }
    let mut result = References::new();
    for (name, (oid, symbolic)) in refs {
        let kind_name = [
            ("refs/heads/", RefKind::Local),
            ("refs/remotes/", RefKind::Remote),
            ("refs/tags/", RefKind::Tag),
        ]
        .into_iter()
        .find_map(|(prefix, kind)| name.strip_prefix(prefix).map(|short| (kind, short)));
        if let Some((mut kind, short)) = kind_name {
            if symbolic {
                kind = match kind {
                    RefKind::Local => RefKind::SymbolicLocal,
                    RefKind::Remote => RefKind::SymbolicRemote,
                    kind => kind,
                };
            }
            let target = peeled.get(&name).cloned().unwrap_or(oid);
            result.entry(target).or_default().push(RefLabel {
                kind,
                name: label_name(short),
            });
        }
    }
    for labels in result.values_mut() {
        labels.sort();
        labels.dedup();
    }
    Ok(result)
}
pub async fn references(path: &Path) -> Result<References, String> {
    match read(path, &["show-ref", "--dereference"]).await {
        Ok(bytes) => parse_references(&bytes),
        Err(error) if error.is_empty() => Ok(References::new()),
        Err(error) => Err(error),
    }
}

pub(crate) async fn history_references(path: &Path) -> Result<References, String> {
    // Read each branch's object ID and symbolic status in the same snapshot.
    // Keep show-ref's recursive tag peeling for annotations.
    let (tags, branches) = tokio::join!(
        read(path, &["show-ref", "--tags", "--dereference"]),
        read(
            path,
            &[
                "for-each-ref",
                "--format=%(objectname)%09%(refname)%09%(symref)",
                "refs/heads/",
                "refs/remotes/",
            ]
        ),
    );
    let tags = match tags {
        Ok(bytes) => bytes,
        Err(error) if error.is_empty() => Vec::new(),
        Err(error) => return Err(error),
    };
    parse_references_with_branch_metadata(&tags, &branches?, str::to_owned)
}
/// Repository default branch, independent of the selected checkout's HEAD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mainline {
    pub reference: String,
    pub tip: String,
    pub ancestry: std::collections::HashSet<String>,
}

pub async fn mainline(path: &Path) -> Result<Option<Mainline>, String> {
    let bytes = read(
        path,
        &[
            "for-each-ref",
            "--format=%(refname)%09%(objectname)%09%(symref)",
            "refs/heads/",
            "refs/remotes/",
        ],
    )
    .await?;
    let text = String::from_utf8_lossy(&bytes);
    let refs: std::collections::BTreeMap<_, _> = text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            Some((fields.next()?, (fields.next()?, fields.next()?)))
        })
        .collect();
    let local = ["refs/heads/main", "refs/heads/master"]
        .into_iter()
        .find(|name| refs.contains_key(name));
    let remote = |name: &str| -> Option<&str> {
        let target = refs.get(name)?.1;
        target.strip_prefix("refs/remotes/")?;
        refs.contains_key(target).then_some(target)
    };
    let selected = local
        .or_else(|| remote("refs/remotes/origin/HEAD"))
        .or_else(|| {
            let candidates: Vec<_> = refs
                .keys()
                .filter(|name| name.starts_with("refs/remotes/") && name.ends_with("/HEAD"))
                .filter_map(|name| remote(name))
                .collect();
            let first = *candidates.first()?;
            let identity = |name: &str| {
                (
                    name.strip_prefix("refs/remotes/")
                        .and_then(|s| s.split_once('/'))
                        .map(|(_, branch)| branch.to_owned()),
                    refs[name].0,
                )
            };
            candidates
                .iter()
                .all(|name| identity(name) == identity(first))
                .then_some(first)
        });
    let Some(selected) = selected else {
        return Ok(None);
    };
    let local_name = selected
        .strip_prefix("refs/remotes/")
        .and_then(|s| s.split_once('/'))
        .map(|(_, name)| format!("refs/heads/{name}"));
    let reference = local_name
        .as_deref()
        .filter(|name| refs.contains_key(name))
        .unwrap_or(selected);
    let tip = refs[reference].0.to_owned();
    let ancestry = read(path, &["rev-list", "--first-parent", &tip, "--"]).await?;
    Ok(Some(Mainline {
        reference: reference.to_owned(),
        tip,
        ancestry: String::from_utf8_lossy(&ancestry)
            .lines()
            .map(str::to_owned)
            .collect(),
    }))
}

static READ_WORKERS: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>> =
    std::sync::Mutex::new(Vec::new());

/// Call after all discovery and history request tasks have been cancelled/joined.
pub async fn drain_reads() {
    let workers = std::mem::take(&mut *READ_WORKERS.lock().expect("Git worker registry"));
    for worker in workers {
        let _ = worker.await;
    }
}

pub(crate) async fn read(path: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    read_input(path, args, None).await
}

async fn read_input(path: &Path, args: &[&str], input: Option<Vec<u8>>) -> Result<Vec<u8>, String> {
    let output = read_output(path, args, input).await?;
    checked_output(output, false)
}

/// Ask Git about checkout-relative paths, including directory-only patterns.
/// A ./ prefix protects filenames that begin with pathspec magic.
pub(crate) async fn ignored_paths(
    root: &Path,
    paths: &[PathBuf],
    no_index: bool,
) -> Result<std::collections::BTreeSet<PathBuf>, String> {
    if paths.is_empty() {
        return Ok(Default::default());
    }
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(b"./");
        input.extend_from_slice(path.as_os_str().as_encoded_bytes());
        input.push(0);
    }
    let mut args = vec!["check-ignore", "-z", "--stdin"];
    if no_index {
        args.push("--no-index");
    }
    let output = read_output(root, &args, Some(input)).await?;
    // Exit 1 means none of the supplied paths matched an ignore rule.
    let bytes = checked_output(output, true)?;
    Ok(bytes
        .split(|b| *b == 0)
        .filter_map(|p| p.strip_prefix(b"./"))
        .map(path_bytes)
        .collect())
}

pub(crate) async fn read_diff(
    path: &Path,
    args: &[&OsStr],
    no_index: bool,
) -> Result<Vec<u8>, String> {
    let output = read_output(path, args, None).await?;
    checked_output(output, no_index)
}

async fn read_output(
    path: &Path,
    args: &[impl AsRef<OsStr>],
    input: Option<Vec<u8>>,
) -> Result<std::process::Output, String> {
    let mut command = Command::new("git");
    command
        .arg("--no-pager")
        .arg("-C")
        .arg(path)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .kill_on_drop(true);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| format!("Could not run Git: {e}"))?;
    let stdin = child.stdin.take();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let (mut sender, receiver) = tokio::sync::oneshot::channel();
    // The worker owns the process independently of the requesting future, so
    // cancellation can kill AND reap it before terminal handoff.
    let worker = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut out = Vec::new();
        let mut err = Vec::new();
        let result = {
            let output = async {
                let write = async move {
                    use tokio::io::AsyncWriteExt;
                    if let (Some(mut stdin), Some(input)) = (stdin, input) {
                        stdin.write_all(&input).await?;
                        stdin.shutdown().await?;
                    }
                    Ok::<_, std::io::Error>(())
                };
                let (_, status, _, _) = tokio::try_join!(
                    write,
                    child.wait(),
                    stdout.read_to_end(&mut out),
                    stderr.read_to_end(&mut err)
                )?;
                Ok::<_, std::io::Error>(status)
            };
            tokio::select! {
                _ = sender.closed() => None,
                result = tokio::time::timeout(Duration::from_secs(30), output) => Some(result),
            }
        };
        let result = match result {
            Some(Ok(Ok(status))) => Ok(std::process::Output {
                status,
                stdout: out,
                stderr: err,
            }),
            other => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                match other {
                    None => return,
                    Some(Err(_)) => Err("Git command timed out".to_string()),
                    Some(Ok(Err(error))) => Err(format!("Could not read Git: {error}")),
                    _ => unreachable!(),
                }
            }
        };
        let _ = sender.send(result);
    });
    {
        let mut workers = READ_WORKERS.lock().expect("Git worker registry");
        workers.retain(|worker| !worker.is_finished());
        workers.push(worker);
    }
    receiver
        .await
        .map_err(|_| "Git reader stopped".to_string())?
}

fn checked_output(output: std::process::Output, no_index: bool) -> Result<Vec<u8>, String> {
    // A no-index diff reports differences with exit status 1. It can also
    // return 1 for path errors, which produce a diagnostic instead of a patch.
    if output.status.success()
        || (no_index
            && output.status.code() == Some(1)
            && (!output.stdout.is_empty() || output.stderr.is_empty()))
    {
        return Ok(output.stdout);
    }
    Err(crate::browser::safe_text(&String::from_utf8_lossy(
        &output.stderr,
    )))
}

pub(crate) fn path_bytes(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(bytes.to_vec()).into()
    }
    #[cfg(windows)]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}
fn output_path(mut bytes: Vec<u8>) -> PathBuf {
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    path_bytes(&bytes)
}

pub fn parse_worktrees(bytes: &[u8]) -> Result<Vec<Worktree>, String> {
    let mut result = Vec::new();
    let mut current: Option<Worktree> = None;
    for field in bytes.split(|b| *b == 0) {
        if field.is_empty() {
            if let Some(item) = current.take() {
                result.push(item);
            }
        } else if let Some(path) = field.strip_prefix(b"worktree ") {
            if current.is_some() {
                return Err("Unterminated Git worktree record".into());
            }
            current = Some(Worktree {
                path: path_bytes(path),
                head: None,
                branch: None,
                bare: false,
                locked: false,
                branch_status: None,
                prunable: false,
            });
        } else {
            let item = current.as_mut().ok_or("Git attribute without worktree")?;
            if let Some(head) = field.strip_prefix(b"HEAD ") {
                item.head = Some(String::from_utf8(head.to_vec()).map_err(|_| "Invalid Git HEAD")?);
            } else if let Some(branch) = field.strip_prefix(b"branch ") {
                item.branch = Some(String::from_utf8_lossy(branch).into_owned());
            } else if field == b"bare" {
                item.bare = true;
            } else if field == b"locked" || field.starts_with(b"locked ") {
                item.locked = true;
            } else if field == b"prunable" || field.starts_with(b"prunable ") {
                item.prunable = true;
            }
        }
    }
    if let Some(item) = current {
        result.push(item);
    }
    Ok(result)
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct Directory {
    pub common_dir: PathBuf,
    pub git_dir: PathBuf,
}
pub async fn resolve_directory(path: &Path) -> Result<Directory, String> {
    let common_dir = output_path(
        read(
            path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .await?,
    );
    let git_dir = output_path(read(path, &["rev-parse", "--absolute-git-dir"]).await?);
    Ok(Directory {
        common_dir,
        git_dir,
    })
}
pub async fn inventory(common_dir: &Path) -> Result<Repository, String> {
    let (inventory, remote_name) = tokio::join!(
        read(common_dir, &["worktree", "list", "--porcelain", "-z"]),
        crate::project::remote_project_name(common_dir),
    );
    let worktrees = parse_worktrees(&inventory?)?;
    Ok(Repository {
        remote_name,
        common_dir: common_dir.to_owned(),
        git_dir: common_dir.to_owned(),
        worktrees,
    })
}
/// Enrich the discovery snapshot. Failed ancestry reads leave the branch name available.
pub(crate) async fn classify_branches(repo: &mut Repository) {
    let path = &repo.common_dir;
    let Ok(Some(main)) = mainline(path).await else {
        return;
    };
    for worktree in &mut repo.worktrees {
        let (Some(branch), Some(head)) = (&worktree.branch, &worktree.head) else {
            continue;
        };
        if head.bytes().all(|b| b == b'0') {
            continue; // Unborn branch reported by worktree list.
        }
        worktree.branch_status = if branch == &main.reference {
            (head == &main.tip).then_some(BranchStatus::Default)
        } else if main.ancestry.contains(head) {
            Some(BranchStatus::Open)
        } else {
            let args = ["merge-base", "--is-ancestor", head, &main.tip];
            match read_output(path, &args, None)
                .await
                .ok()
                .and_then(|out| out.status.code())
            {
                Some(0) => Some(BranchStatus::Merged),
                Some(1) => Some(BranchStatus::Open),
                _ => None,
            }
        };
    }
}

pub async fn discover(path: &Path) -> Result<Repository, String> {
    let directory = resolve_directory(path).await?;
    inventory(&directory.common_dir).await
}

pub fn parse_commits(bytes: &[u8]) -> Result<Vec<CommitRecord>, String> {
    bytes
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let fields: Vec<_> = line.split(|b| *b == 0).collect();
            if fields.len() != 5
                || !fields[0].is_empty()
                || !fields[4].is_empty()
                || ![40, 64].contains(&fields[1].len())
                || !fields[1].iter().all(u8::is_ascii_hexdigit)
            {
                return Err("Malformed Git commit record".into());
            }
            let parents = if fields[2].is_empty() {
                Vec::new()
            } else {
                fields[2]
                    .split(|b| *b == b' ')
                    .map(|parent| {
                        if parent.len() != fields[1].len()
                            || !parent.iter().all(u8::is_ascii_hexdigit)
                        {
                            return Err("Malformed Git parent ID".into());
                        }
                        Ok(String::from_utf8_lossy(parent).into_owned())
                    })
                    .collect::<Result<Vec<_>, String>>()?
            };
            Ok(CommitRecord {
                stash: None,
                oid: String::from_utf8_lossy(fields[1]).into_owned(),
                parents,
                subject: crate::browser::safe_text(&String::from_utf8_lossy(fields[3])),
            })
        })
        .collect()
}

/// Expanding prefixes preserve lane context; independent --skip pages do not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub oid: Option<String>,
    pub branch: Option<String>,
}
pub async fn head(path: &Path) -> Result<Head, String> {
    let branch = read(path, &["symbolic-ref", "--quiet", "HEAD"])
        .await
        .ok()
        .map(|bytes| {
            String::from_utf8_lossy(&bytes)
                .trim()
                .trim_start_matches("refs/heads/")
                .to_owned()
        });
    match read(path, &["rev-parse", "--verify", "HEAD^{commit}"]).await {
        Ok(bytes) => {
            let oid = String::from_utf8_lossy(&bytes).trim().to_owned();
            if ![40, 64].contains(&oid.len()) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("Invalid HEAD object ID".into());
            }
            Ok(Head {
                oid: Some(oid),
                branch,
            })
        }
        Err(error) => {
            if let Some(branch) = &branch {
                let name = format!("refs/heads/{branch}");
                let refs = read(path, &["for-each-ref", "--format=%(refname)", &name]).await?;
                if !String::from_utf8_lossy(&refs)
                    .lines()
                    .any(|line| line == name)
                {
                    return Ok(Head {
                        oid: None,
                        branch: Some(branch.clone()),
                    });
                }
            }
            Err(error)
        }
    }
}
pub async fn history(path: &Path, limit: usize) -> Result<Vec<CommitRecord>, String> {
    history_at(path, limit, None).await
}
pub async fn history_at(
    path: &Path,
    limit: usize,
    head: Option<&str>,
) -> Result<Vec<CommitRecord>, String> {
    let visible_limit = limit.max(1);
    let stashes = stash_records(path).await?;
    let limit = format!("--max-count={visible_limit}");
    let mut args = vec![
        "log",
        "--exclude=refs/stash",
        "--all",
        "--topo-order",
        "--color=never",
        "--no-show-signature",
        "--no-notes",
        "--format=%x00%H%x00%P%x00%s%x00",
        &limit,
    ];
    if let Some(oid) = head {
        if ![40, 64].contains(&oid.len()) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid HEAD object ID".into());
        }
        args.push(oid);
    }
    // Include bases that have become unreachable from branches, without walking
    // the stash's index/untracked snapshot parents. stdin avoids argument limits.
    args.push("--stdin");
    args.push("--");
    let bases = stashes
        .iter()
        .filter_map(|s| s.stash.as_ref())
        .map(|s| format!("{}\n", s.base))
        .collect::<String>();
    let mut records = parse_commits(&read_input(path, &args, Some(bases.into_bytes())).await?)?;
    if records.iter().any(|record| record.parents.is_empty())
        && read(path, &["rev-parse", "--is-shallow-repository"]).await? == b"true\n"
    {
        let input = records
            .iter()
            .filter(|record| record.parents.is_empty())
            .map(|record| format!("{}\n", record.oid))
            .collect::<String>()
            .into_bytes();
        let bytes = read_input(path, &["cat-file", "--batch"], Some(input)).await?;
        let mut remaining = bytes.as_slice();
        for record in records
            .iter_mut()
            .filter(|record| record.parents.is_empty())
        {
            let end = remaining
                .iter()
                .position(|b| *b == b'\n')
                .ok_or("Malformed commit batch header")?;
            let header = String::from_utf8_lossy(&remaining[..end]);
            let fields: Vec<_> = header.split_whitespace().collect();
            if fields.len() != 3 || fields[0] != record.oid || fields[1] != "commit" {
                return Err("Malformed commit batch object".into());
            }
            let size = fields[2]
                .parse::<usize>()
                .map_err(|_| "Malformed commit batch size")?;
            remaining = &remaining[end + 1..];
            let object = remaining.get(..size).ok_or("Truncated commit batch")?;
            for line in object
                .split(|b| *b == b'\n')
                .take_while(|line| !line.is_empty())
            {
                if let Some(parent) = line.strip_prefix(b"parent ") {
                    if parent.len() != record.oid.len() || !parent.iter().all(u8::is_ascii_hexdigit)
                    {
                        return Err("Malformed raw commit parent".into());
                    }
                    record
                        .parents
                        .push(String::from_utf8_lossy(parent).into_owned());
                }
            }
            if remaining.get(size) != Some(&b'\n') {
                return Err("Malformed commit batch separator".into());
            }
            remaining = &remaining[size + 1..];
        }
    }
    Ok(project_stashes(records, stashes, visible_limit))
}

async fn stash_records(path: &Path) -> Result<Vec<CommitRecord>, String> {
    // The history reader runs in the common Git directory, including bare
    // repositories. `git stash list` requires a checkout; read its reflog directly.
    let refs = read(path, &["for-each-ref", "--format=%(refname)", "refs/stash"]).await?;
    if !refs
        .split(|b| *b == b'\n')
        .any(|name| name == b"refs/stash")
    {
        return Ok(Vec::new());
    }
    let bytes = read(
        path,
        &[
            "reflog",
            "show",
            "--color=never",
            "--no-show-signature",
            "--no-notes",
            "--format=%x00%H%x00%P%x00%gs%x00",
            "refs/stash",
            "--",
        ],
    )
    .await?;
    let mut records: Vec<CommitRecord> = Vec::new();
    for (index, mut record) in parse_commits(&bytes)?.into_iter().enumerate() {
        if record.parents.len() < 2 {
            return Err("Malformed stash: expected base and index parents".into());
        }
        let selector = format!("stash@{{{index}}}");
        if let Some(existing) = records.iter_mut().find(|s| s.oid == record.oid) {
            existing.stash.as_mut().unwrap().selectors.push(selector);
            continue;
        }
        let base = record.parents[0].clone();
        record.parents = vec![base.clone()];
        record.stash = Some(Stash {
            selectors: vec![selector],
            base,
        });
        records.push(record);
    }
    Ok(records)
}

/// Insert stash leaves before their bases. This preserves the ordinary graph's
/// topological order and stable prefixes while counting only visible nodes.
fn project_stashes(
    records: Vec<CommitRecord>,
    stashes: Vec<CommitRecord>,
    limit: usize,
) -> Vec<CommitRecord> {
    use std::collections::{HashMap, HashSet};
    let by_oid: HashMap<_, _> = stashes.iter().map(|s| (s.oid.as_str(), s)).collect();
    let mut by_base: HashMap<&str, Vec<&CommitRecord>> = HashMap::new();
    for stash in &stashes {
        by_base
            .entry(&stash.stash.as_ref().unwrap().base)
            .or_default()
            .push(stash);
    }
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for record in records {
        if let Some(children) = by_base.get(record.oid.as_str()) {
            for stash in children {
                if seen.insert(stash.oid.clone()) {
                    result.push((*stash).clone());
                }
            }
        }
        if seen.insert(record.oid.clone()) {
            let projected = by_oid.get(record.oid.as_str()).map(|s| (*s).clone());
            result.push(projected.unwrap_or(record));
        }
        if result.len() >= limit {
            break;
        }
    }
    result.truncate(limit);
    result
}

/// Bare repositories have no checkout root.
pub async fn checkout_path(path: &Path) -> Result<Option<PathBuf>, String> {
    if read(path, &["rev-parse", "--is-bare-repository"]).await? == b"true\n" {
        return Ok(None);
    }
    Ok(Some(output_path(
        read(path, &["rev-parse", "--show-toplevel"]).await?,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worktrees_keep_unusual_paths_and_states() {
        let rows = parse_worktrees(b"worktree /tmp/with\nnewline\0HEAD abc\0detached\0locked reason\0\0worktree /tmp/bare\0bare\0\0").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].path, PathBuf::from("/tmp/with\nnewline"));
        assert!(rows[0].locked);
        assert!(rows[1].bare);
    }
    #[test]
    fn references_are_typed_sorted_and_peeled() {
        let commit = "a".repeat(40);
        let tag = "b".repeat(40);
        let data = format!(
            "{commit} refs/remotes/origin/main\n{tag} refs/tags/v1\n{commit} refs/tags/v1^{{}}\n{commit} refs/heads/z\n{commit} refs/heads/a,branch\n{commit} refs/tags/light\n{commit} refs/stash\n"
        );
        let refs = parse_references(data.as_bytes()).unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(
            refs[&commit]
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            vec!["a,branch", "z", "origin/main", "light", "v1"]
        );
        assert_eq!(refs[&commit][2].kind, RefKind::Remote);
        assert_eq!(refs[&commit][3].kind, RefKind::Tag);
        assert!(parse_references(b"").unwrap().is_empty());
        assert!(parse_references(b"oops refs/heads/main").is_err());
    }

    #[test]
    fn references_keep_exact_branch_names_and_identify_symbolic_aliases() {
        let commit = "a".repeat(40);
        let name = "feature/mark\u{202e}";
        let metadata = format!(
            "{commit}\trefs/heads/{name}\t\n{commit}\trefs/remotes/origin/HEAD\trefs/remotes/origin/main\n{commit}\trefs/remotes/upstream/HEAD\t\n"
        );
        let public_data = format!("{commit} refs/heads/{name}\n");
        let public_refs = parse_references(public_data.as_bytes()).unwrap();
        assert_eq!(
            public_refs[&commit][0].name,
            crate::browser::safe_text(name)
        );
        let refs =
            parse_references_with_branch_metadata(b"", metadata.as_bytes(), str::to_owned).unwrap();
        let labels = &refs[&commit];
        assert_eq!(labels[0].name, name);
        assert!(labels[0].is_branch());
        assert_eq!(labels[1].name, "upstream/HEAD");
        assert!(labels[1].is_branch());
        assert_eq!(labels[2].name, "origin/HEAD");
        assert!(!labels[2].is_branch());
    }
}
