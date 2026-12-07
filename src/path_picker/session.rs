//! Destinations from the global project inventory. Logical parents can live elsewhere on disk.
use super::*;
use crate::browser::{Browser, ProjectResult};
use std::collections::BTreeMap;

struct Entry {
    path: PathBuf,
    label: String,
    children: Vec<Entry>,
}

struct Project {
    result: ProjectResult,
    tree: Entry,
}

pub(super) struct SessionTree {
    projects: Vec<Project>,
    direct: bool,
    filter: String,
    origin: Option<PathBuf>,
    revision: u64,
    interacted: bool,
    labels: BTreeMap<PathBuf, String>,
}

impl Entry {
    fn rows(
        &self,
        depth: usize,
        expanded: &BTreeSet<PathBuf>,
        rows: &mut Vec<Row>,
        labels: &mut BTreeMap<PathBuf, String>,
    ) {
        let open = !self.children.is_empty() && expanded.contains(&self.path);
        labels.insert(
            self.path.clone(),
            format!(
                "{}{} {}",
                "  ".repeat(depth),
                if self.children.is_empty() {
                    " "
                } else if open {
                    "▾"
                } else {
                    "▸"
                },
                self.label
            ),
        );
        rows.push(Row {
            path: self.path.clone(),
            depth,
            expanded: open,
            error: None,
        });
        if open {
            for child in &self.children {
                child.rows(depth + 1, expanded, rows, labels);
            }
        }
    }
}

pub(crate) async fn validate_session_target(
    attempt: &Path,
    branch_origin: Option<&Path>,
) -> Result<PathBuf, String> {
    let path = attempt.to_owned();
    let target = tokio::task::spawn_blocking(move || {
        if path.to_str().is_none() {
            return Err("This folder name cannot be entered as UTF-8.".into());
        }
        crate::relocation::accessible_destination(&path)
    })
    .await
    .map_err(|error| error.to_string())??;
    if let Some(origin) = branch_origin {
        crate::worktrees::validate_branch(origin, &target).await?;
    }
    Ok(target)
}

impl Picker {
    pub(crate) fn for_session_move(
        launch: PathBuf,
        browser: &Browser,
        origin: Option<&Path>,
        branches_only: bool,
    ) -> Self {
        let mut picker = Self::new(launch);
        picker.branches_only = branches_only;
        picker.loading = false;
        picker.session = Some(SessionTree {
            projects: Vec::new(),
            direct: false,
            filter: String::new(),
            origin: origin.map(Path::to_owned),
            labels: BTreeMap::new(),
            revision: browser.view_revision,
            interacted: false,
        });
        picker.load_inventory(browser);
        picker
    }

    pub(crate) fn refresh_session_inventory(&mut self, browser: &Browser) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.revision != browser.view_revision)
        {
            self.load_inventory(browser);
        }
    }

    fn load_inventory(&mut self, browser: &Browser) {
        let state = self.session.as_mut().unwrap();
        let origin = state.origin.as_deref();
        let branches_only = self.branches_only;
        let repos: BTreeMap<_, _> = browser
            .repositories
            .values()
            .filter_map(|repo| Some((repo.worktrees.first()?.path.as_path(), repo)))
            .collect();
        let checkout_roots: BTreeMap<_, _> = repos
            .iter()
            .flat_map(|(project, repo)| {
                repo.worktrees
                    .iter()
                    .map(move |wt| (wt.path.as_path(), *project))
            })
            .collect();
        let owner = |path: &Path| {
            path.ancestors().find_map(|dir| {
                checkout_roots
                    .get(dir)
                    .map(|project| (dir.to_owned(), project.to_path_buf()))
            })
        };
        let source_repo = origin.and_then(owner);
        let mut folders: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
        if !branches_only {
            for path in browser
                .catalog()
                .iter()
                .chain(browser.unsaved_live_sessions())
                .filter_map(|s| s.cwd.as_deref())
                .chain(origin)
            {
                if let Some((checkout, _)) = owner(path)
                    && checkout != path
                    && !matches!(
                        browser.folders.get(path),
                        Some(
                            crate::domain::FolderStatus::Unlinked
                                | crate::domain::FolderStatus::Inaccessible { .. }
                        )
                    )
                {
                    folders.entry(checkout).or_default().insert(path.to_owned());
                }
            }
        }
        let mut projects = Vec::new();
        for result in browser.project_results("") {
            if branches_only
                && !source_repo
                    .as_ref()
                    .is_some_and(|(_, root)| root == &result.root)
            {
                continue;
            }
            if matches!(
                browser.folders.get(&result.root),
                Some(
                    crate::domain::FolderStatus::Unlinked
                        | crate::domain::FolderStatus::Inaccessible { .. }
                )
            ) && !repos.contains_key(result.root.as_path())
            {
                continue;
            }
            let mut tree = Entry {
                path: result.root.clone(),
                label: result.name.clone(),
                children: Vec::new(),
            };
            if let Some(repo) = repos.get(result.root.as_path()) {
                for wt in &repo.worktrees {
                    if wt.bare || wt.prunable || (branches_only && wt.branch.is_none()) {
                        continue;
                    }
                    let branch = wt.branch.as_deref().unwrap_or("Detached HEAD");
                    let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
                    let children = folders
                        .remove(&wt.path)
                        .into_iter()
                        .flatten()
                        .map(|path| Entry {
                            label: path
                                .strip_prefix(&wt.path)
                                .unwrap_or(&path)
                                .display()
                                .to_string(),
                            path,
                            children: Vec::new(),
                        })
                        .collect();
                    if wt.path == tree.path {
                        tree.label = format!("{} · {}", result.name, branch);
                        tree.children.extend(children);
                    } else {
                        tree.children.push(Entry {
                            label: format!(
                                "{}{} · {}",
                                crate::git::WORKTREE_MARKER,
                                wt.path
                                    .file_name()
                                    .unwrap_or(wt.path.as_os_str())
                                    .to_string_lossy(),
                                branch
                            ),
                            path: wt.path.clone(),
                            children,
                        });
                    }
                }
                // A detached main checkout is only a grouping row in the branch picker.
                if branches_only
                    && repo
                        .worktrees
                        .first()
                        .is_some_and(|wt| wt.branch.is_none() || wt.bare || wt.prunable)
                {
                    for child in tree.children {
                        projects.push(Project {
                            result: result.clone(),
                            tree: child,
                        });
                    }
                    continue;
                }
            }
            projects.push(Project { result, tree });
        }
        let known_project = source_repo
            .as_ref()
            .map(|(_, root)| root.clone())
            .or_else(|| {
                origin.and_then(|path| {
                    path.ancestors()
                        .find(|dir| projects.iter().any(|p| p.result.root == *dir))
                        .map(Path::to_owned)
                })
            });
        if !state.interacted || self.selected.is_none() {
            if let Some((checkout, root)) = source_repo {
                self.expanded.insert(root);
                self.expanded.insert(checkout);
            }
            self.selected = origin
                .filter(|path| {
                    !matches!(
                        browser.folders.get(*path),
                        Some(
                            crate::domain::FolderStatus::Unlinked
                                | crate::domain::FolderStatus::Inaccessible { .. }
                        )
                    )
                })
                .map(Path::to_owned);
        }
        state.projects = projects;
        state.revision = browser.view_revision;
        self.rebuild_session_rows(known_project.as_deref());
    }

    fn rebuild_session_rows(&mut self, fallback: Option<&Path>) {
        let tree = self.session.as_mut().unwrap();
        let query = tree.filter.to_lowercase();
        self.rows.clear();
        tree.labels.clear();
        for project in &tree.projects {
            if project.result.matches_filter(&query) {
                project
                    .tree
                    .rows(0, &self.expanded, &mut self.rows, &mut tree.labels);
            }
        }
        if !self
            .rows
            .iter()
            .any(|row| Some(&row.path) == self.selected.as_ref())
        {
            self.selected = self
                .rows
                .iter()
                .find(|row| Some(row.path.as_path()) == fallback)
                .or_else(|| self.rows.first())
                .map(|row| row.path.clone());
        }
    }

    pub(super) fn click_session_row(&mut self, path: &Path) -> bool {
        if !self.rows.iter().any(|row| row.path == path) {
            return false;
        }
        let highlighted = self.selected.as_deref() == Some(path);
        let tree = self.session.as_mut().unwrap();
        tree.direct = false;
        tree.interacted = true;
        self.focus = 1;
        self.selected = Some(path.to_owned());
        if highlighted {
            if !self.expanded.remove(path) {
                self.expanded.insert(path.to_owned());
            }
            self.rebuild_session_rows(None);
        }
        true
    }

    pub(crate) fn session_filter(&self) -> Option<&str> {
        self.session.as_ref().map(|s| s.filter.as_str())
    }
    pub(crate) fn session_label(&self, path: &Path) -> Option<&str> {
        self.session.as_ref()?.labels.get(path).map(String::as_str)
    }
    pub(crate) fn branch_origin(&self) -> Option<PathBuf> {
        self.session
            .as_ref()
            .filter(|_| self.branches_only)?
            .origin
            .clone()
    }
    pub(crate) fn focus_path(&mut self) {
        self.focus = 0;
        if let Some(tree) = self.session.as_mut() {
            tree.direct = true;
            tree.interacted = true;
        }
    }
    pub(crate) fn session_target(&self, input: &str) -> Option<PathBuf> {
        if !self.session.as_ref()?.direct {
            return self.selected.clone();
        }
        if input.is_empty() {
            return None;
        }
        if input == "~" {
            return self.home.clone();
        }
        if let Some(path) = input.strip_prefix("~/") {
            return self.home.as_ref().map(|home| home.join(path));
        }
        Some(self.launch.join(input))
    }

    pub(super) fn session_key(&mut self, input: &mut String, key: KeyEvent) -> bool {
        let tree = self.session.as_mut().unwrap();
        tree.interacted = true;
        let review = key.kind != crossterm::event::KeyEventKind::Repeat;
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                let order = [1, 0, 3, 2];
                let i = order.iter().position(|i| *i == self.focus).unwrap_or(0);
                self.focus = order[(i + if key.code == KeyCode::Tab { 1 } else { 3 }) % 4];
                if self.focus < 2 {
                    tree.direct = self.focus == 0;
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') if self.focus == 2 => return review,
            KeyCode::Enter if self.focus == 1 || self.focus == 0 => return review,
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.focus_path();
                input.clear();
                self.caret = 0;
            }
            _ if self.focus == 0 => {
                crate::modal::edit(input, &mut self.caret, key);
            }
            _ if self.focus != 1 => {}
            KeyCode::Left | KeyCode::Right => {
                if let Some(path) = self.selected.clone() {
                    if key.code == KeyCode::Right {
                        self.expanded.insert(path);
                    } else {
                        self.expanded.remove(&path);
                    }
                    self.rebuild_session_rows(None);
                }
            }
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End => {
                let i = self
                    .rows
                    .iter()
                    .position(|row| Some(&row.path) == self.selected.as_ref())
                    .unwrap_or(0);
                if !self.rows.is_empty() {
                    let next = self.page.borrow().select(key.code, i, self.rows.len());
                    self.selected = Some(self.rows[next].path.clone());
                }
            }
            KeyCode::Backspace => {
                tree.filter.pop();
                self.rebuild_session_rows(None);
            }
            KeyCode::Char(c)
                if !c.is_control() && (key.modifiers - KeyModifiers::SHIFT).is_empty() =>
            {
                tree.filter.push(c);
                self.rebuild_session_rows(None);
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn install(browser: &mut Browser, root: &Path, others: &[(&Path, Option<&str>)]) {
        let mut worktrees = Vec::new();
        for (path, branch) in std::iter::once((root, Some("main"))).chain(others.iter().copied()) {
            worktrees.push(crate::git::Worktree {
                path: path.to_owned(),
                branch: branch.map(str::to_owned),
                head: None,
                branch_status: None,
                bare: false,
                locked: false,
                prunable: false,
            });
        }
        browser.install_repository(crate::git::Repository {
            remote_name: None,
            common_dir: root.join(".git"),
            git_dir: root.join(".git"),
            worktrees,
        });
    }

    #[test]
    fn global_checkouts_refresh_without_losing_selection_filter_or_path_draft() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("alpha");
        let linked = tmp.path().join("elsewhere");
        let second = tmp.path().join("beta");
        let mut browser = Browser::new(vec![]);
        browser.focus_root = Some(root.clone());
        let mut picker =
            Picker::for_session_move(tmp.path().into(), &browser, Some(&linked), false);
        install(&mut browser, &root, &[(&linked, Some("feature"))]);
        picker.refresh_session_inventory(&browser);
        assert_eq!(picker.focus, 1);
        assert_eq!(picker.selected.as_ref(), Some(&linked));
        assert_eq!(picker.rows[1].depth, 1);
        assert!(picker.session_label(&linked).unwrap().contains("feature"));
        let mut input = String::new();
        assert!(picker.key(&mut input, KeyCode::Enter.into()));
        picker.key(&mut input, KeyCode::Tab.into());
        picker.paste(&mut input, "outside");
        assert_eq!(
            picker.session_target(&input),
            Some(tmp.path().join("outside"))
        );
        picker.key(&mut input, KeyCode::BackTab.into());
        install(&mut browser, &second, &[]);
        picker.refresh_session_inventory(&browser);
        assert_eq!(picker.selected.as_ref(), Some(&linked));
        assert_eq!(picker.rows.len(), 3);
        picker.key(&mut input, KeyCode::Char('b').into());
        assert_eq!(picker.rows.len(), 1);
        assert_eq!(picker.selected.as_ref(), Some(&second));
        picker.key(&mut input, KeyCode::Backspace.into());
        assert!(picker.click_path(&mut input, &root, false));
        picker.key(&mut input, KeyCode::Left.into());
        assert_eq!(picker.rows.len(), 2);
        picker.key(&mut input, KeyCode::Right.into());
        assert!(picker.click_path(&mut input, &linked, false));
        picker.focus = 2;
        assert!(picker.key(&mut input, KeyCode::Enter.into()));
        assert_eq!(picker.session_target(&input), Some(linked));
        assert_eq!(input, "outside");
    }

    #[tokio::test]
    async fn direct_entry_rechecks_access_and_enforces_branch_eligibility() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let external = tmp.path().join("other checkout");
        let ordinary = tmp.path().join("plain");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&ordinary).unwrap();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .current_dir(&root)
                    .args([
                        "-c",
                        "core.hooksPath=/dev/null",
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=fixture@example.invalid"
                    ])
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        };
        git(&["init", "-b", "main"]);
        git(&["commit", "--allow-empty", "-m", "fixture"]);
        git(&["worktree", "add", "--detach", external.to_str().unwrap()]);
        assert_eq!(
            validate_session_target(&root, Some(&external))
                .await
                .unwrap(),
            root
        );
        assert!(
            validate_session_target(&external, Some(&external))
                .await
                .is_err()
        );
        assert!(
            validate_session_target(&ordinary, Some(&external))
                .await
                .is_err()
        );
        assert_eq!(
            validate_session_target(&ordinary, None).await.unwrap(),
            ordinary
        );
        std::fs::remove_dir(&ordinary).unwrap();
        assert!(
            validate_session_target(&ordinary, None)
                .await
                .unwrap_err()
                .contains("accessible")
        );
    }

    #[test]
    fn missing_source_falls_back_to_project_and_branch_mode_excludes_other_projects() {
        let root = Path::new("/one");
        let branch = Path::new("/external");
        let detached = Path::new("/detached");
        let mut browser = Browser::new(vec![]);
        install(
            &mut browser,
            root,
            &[(branch, Some("feature")), (detached, None)],
        );
        install(&mut browser, Path::new("/another"), &[]);
        let missing = detached.join("gone");
        browser
            .folders
            .insert(missing.clone(), crate::domain::FolderStatus::Unlinked);
        let picker = Picker::for_session_move("/launch".into(), &browser, Some(&missing), false);
        assert_eq!(picker.selected.as_deref(), Some(root));
        let mut picker = Picker::for_session_move("/launch".into(), &browser, Some(detached), true);
        assert_eq!(
            picker
                .rows
                .iter()
                .map(|r| r.path.as_path())
                .collect::<Vec<_>>(),
            [root, branch]
        );
        let mut input = String::new();
        picker.paste(&mut input, "outside");
        assert_eq!(
            picker.session_target(&input).as_deref(),
            Some(Path::new("/launch/outside"))
        );
        assert_eq!(picker.branch_origin().as_deref(), Some(detached));
    }
}
