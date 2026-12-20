use super::{Browser, OpenSessionRow, open_session_labels};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Project {
    Repository(PathBuf),
    Folder(PathBuf),
    Unknown,
}

fn project(browser: &Browser, cwd: Option<&Path>) -> Project {
    let Some(cwd) = cwd else {
        return Project::Unknown;
    };
    match browser
        .ownership
        .get(cwd)
        .and_then(|owner| owner.effective())
    {
        Some(crate::git_discovery::Outcome::Repository { repository, .. }) => {
            Project::Repository(repository.common_dir.clone())
        }
        _ => Project::Folder(cwd.to_owned()),
    }
}

fn checkout_root<'a>(browser: &'a Browser, row: &OpenSessionRow) -> Option<&'a Path> {
    let cwd = row.session.cwd.as_ref()?;
    match browser.ownership.get(cwd)?.effective()? {
        crate::git_discovery::Outcome::Repository { root, .. } => root.as_deref(),
        _ => None,
    }
}

/// The selected folder and terminal have their own monitors. Watch the other
/// repositories represented in the open Activity or Projects view.
#[derive(Default)]
pub(super) struct RepositoryWatches {
    revision: Option<(u64, bool, Option<crate::browser::FolderScope>)>,
    projects: BTreeSet<PathBuf>,
    pub monitors: BTreeMap<PathBuf, crate::git_watch::Monitor>,
}

impl RepositoryWatches {
    pub fn update(
        &mut self,
        browser: &Browser,
        open: bool,
        folders: bool,
        search: &BTreeSet<PathBuf>,
        covered: [Option<&Path>; 2],
    ) {
        let revision = (open || folders).then(|| {
            (
                browser.view_revision,
                open,
                folders.then(|| browser.folder_scope()),
            )
        });
        if self.revision != revision {
            self.revision = revision;
            self.projects.clear();
            if folders {
                self.projects
                    .extend(browser.folder_tree().iter().filter_map(|row| {
                        row.checkout
                            .as_ref()
                            .map(|checkout| checkout.repository.clone())
                    }));
            }
            if open {
                for (session, _) in browser.activity_sessions().0 {
                    if let Project::Repository(id) = project(browser, session.cwd.as_deref()) {
                        self.projects.insert(id);
                    }
                }
            }
        }
        self.monitors.retain(|id, _| {
            (self.projects.contains(id) || search.contains(id))
                && !covered.contains(&Some(id.as_path()))
        });
        for id in self.projects.union(search) {
            if !covered.contains(&Some(id.as_path())) {
                self.monitors.entry(id.clone()).or_default().context(
                    Some(id.clone()),
                    browser.git_generation,
                    true,
                );
            }
        }
    }
}

pub(super) fn rows(
    browser: &Browser,
    feedback: &super::stop_rows::StopRows,
) -> Vec<OpenSessionRow> {
    let (mut sessions, open_count) = browser.activity_sessions();
    for row in feedback.iter() {
        if !sessions
            .iter()
            .any(|(session, _)| session.key == row.session.key)
        {
            sessions.push((
                row.session.clone(),
                browser.runtime_status(&row.session.key),
            ));
        }
    }
    let mut rows: Vec<_> = sessions
        .into_iter()
        .enumerate()
        .map(|(index, (session, status))| OpenSessionRow {
            last_input: browser.last_user_input(&session.key),
            is_open: index < open_count
                && !feedback.get(&session.key).is_some_and(|row| row.stopped()),
            session,
            status,
            depth: 0,
            first_in_project: false,
            inherits_worktree: false,
        })
        .collect();
    let indices: BTreeMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| (&row.session.key, index))
        .collect();
    let mut parents: Vec<_> = rows
        .iter()
        .map(|row| {
            row.session
                .display_parent_key()
                .and_then(|key| indices.get(&key).copied())
        })
        .collect();
    let newest = subtree_times(&rows, &mut parents);

    let mut order: Vec<_> = (0..rows.len()).collect();
    order.sort_by_cached_key(|&index| {
        let session = &rows[index].session;
        (
            Reverse(newest[index]),
            session.title.to_lowercase(),
            &session.key,
        )
    });
    let mut children = vec![Vec::new(); rows.len()];
    let mut groups: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for index in order {
        if let Some(parent) = parents[index] {
            if let Some(root) = checkout_root(browser, &rows[index]) {
                rows[index].inherits_worktree = checkout_root(browser, &rows[parent]) == Some(root);
            }
            children[parent].push(index);
        } else {
            groups
                .entry(project(browser, rows[index].session.cwd.as_deref()))
                .or_default()
                .push(index);
        }
    }
    // Groups already have alphabetical identity order as a final tie breaker.
    let mut groups: Vec<_> = groups.into_values().collect();
    groups.sort_by_cached_key(|roots| {
        let head = roots[0];
        (
            Reverse(newest[head]),
            open_session_labels(None, browser, rows[head].session.cwd.as_deref())
                .1
                .to_lowercase(),
        )
    });

    let mut ordered = Vec::with_capacity(rows.len());
    let mut rows: Vec<_> = rows.into_iter().map(Some).collect();
    for roots in groups {
        let first = roots[0];
        let mut stack: Vec<_> = roots.into_iter().rev().map(|root| (root, 0)).collect();
        while let Some((index, depth)) = stack.pop() {
            let mut row = rows[index].take().expect("unique Activity panel row");
            row.first_in_project = index == first;
            row.depth = depth;
            ordered.push(row);
            stack.extend(
                children[index]
                    .iter()
                    .rev()
                    .map(|&child| (child, depth + 1)),
            );
        }
    }
    ordered
}

// Process leaves first so each branch passes its newest input to its parent once.
fn subtree_times(rows: &[OpenSessionRow], parents: &mut [Option<usize>]) -> Vec<Option<i64>> {
    let mut remaining = vec![0; rows.len()];
    for parent in parents.iter().flatten() {
        remaining[*parent] += 1;
    }
    let mut leaves: Vec<_> = (0..rows.len()).filter(|&i| remaining[i] == 0).collect();
    let mut newest: Vec<_> = rows.iter().map(|row| row.last_input).collect();
    while let Some(index) = leaves.pop() {
        if let Some(parent) = parents[index] {
            newest[parent] = newest[parent].max(newest[index]);
            remaining[parent] -= 1;
            if remaining[parent] == 0 {
                leaves.push(parent);
            }
        }
    }
    // Only cycle members remain. Promote each to a root, preserving valid descendants.
    for (parent, count) in parents.iter_mut().zip(remaining) {
        if count > 0 {
            *parent = None;
        }
    }
    newest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        browser::Update,
        domain::{RuntimeStatus, Subagent},
        git_sessions::tests::{add_session, fixture},
    };

    #[tokio::test]
    async fn live_attachment_survives_saved_overview_in_activity_and_catalog() {
        let (mut browser, _) = fixture().await;
        let mut add = |name| {
            add_session(
                &mut browser,
                name,
                "/repo",
                "/repo",
                "/repo/.git",
                RuntimeStatus::Idle,
                1,
            )
        };
        let parent = add("Crypts");
        let child = add("Generate trap door action icons");
        let mut live = browser.saved_session(&child).unwrap();
        live.attached_to_thread_id = Some(parent.native_id.clone());
        browser.apply(Update::StandaloneLive {
            generation: browser.generation,
            source: 0,
            poll_started: std::time::Instant::now(),
            threads: [(child.clone(), (RuntimeStatus::Idle, Some(live)))].into(),
            waiting: Default::default(),
        });
        let sessions = rows(&browser, &Default::default());
        assert!(sessions.windows(2).any(|pair| pair[0].session.key == parent
            && pair[1].session.key == child
            && pair[1].depth == 1));
        let catalog = browser.catalog();
        let chat = catalog.iter().find(|row| row.key == child).unwrap();
        assert_eq!(chat.display_parent_key(), Some(parent));
    }

    #[tokio::test]
    async fn activity_orders_project_families_by_descendant_input() {
        let (mut browser, _) = fixture().await;
        for (name, cwd, repo, parent, status) in [
            (
                "Parent",
                "/repo",
                "/repo/.git",
                None,
                RuntimeStatus::Unloaded,
            ),
            (
                "Sibling",
                "/repo/src",
                "/repo/.git",
                Some("Parent"),
                RuntimeStatus::Idle,
            ),
            (
                "Child",
                "/worktree",
                "/repo/.git",
                Some("Parent"),
                RuntimeStatus::Unloaded,
            ),
            (
                "Grandchild",
                "/other",
                "/other/.git",
                Some("Child"),
                RuntimeStatus::Idle,
            ),
            (
                "Other root",
                "/worktree",
                "/repo/.git",
                None,
                RuntimeStatus::Idle,
            ),
            (
                "Other project",
                "/other",
                "/other/.git",
                None,
                RuntimeStatus::Running,
            ),
        ] {
            let root = if cwd == "/repo/src" { "/repo" } else { cwd };
            let key = add_session(&mut browser, name, cwd, root, repo, status, 1);
            if let Some(time) = match name {
                "Grandchild" => Some(1000),
                "Other project" => Some(945),
                "Other root" => Some(900),
                "Sibling" => Some(850),
                _ => None,
            } {
                browser.input_times.insert(key.clone(), time);
            }
            if name == "Parent" {
                browser.mark_session_archived(&key);
            }
            if let Some(parent) = parent {
                let mut session = browser.saved_session(&key).unwrap();
                if name == "Child" {
                    session.attached_to_thread_id = Some(parent.into());
                } else {
                    session.subagent = Some(Subagent {
                        parent_id: Some(parent.into()),
                        ..Subagent::default()
                    });
                }
                session.updated_at += 1;
                browser.apply(Update::Page {
                    source: 0,
                    generation: browser.generation,
                    sessions: vec![session],
                    warnings: vec![],
                });
            }
        }
        let rows = rows(&browser, &Default::default());
        for row in &rows {
            assert_eq!(row.inherits_worktree, row.session.title == "Sibling");
        }
        let picker = super::super::OpenSessionPicker::default();
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL);
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL);
        assert_eq!(picker.navigate(&rows, 2, down), 5);
        assert_eq!(picker.navigate(&rows, 5, up), 0);
        assert_eq!(picker.navigate(&rows, 2, up), 2);
        assert_eq!(picker.navigate(&rows, 5, down), 5);
        assert_eq!(picker.navigate(&rows, 2, KeyCode::Down.into()), 3);
        let actual: Vec<_> = rows
            .iter()
            .map(|r| {
                (
                    r.session.title.as_str(),
                    r.depth,
                    r.last_input,
                    r.is_open,
                    r.first_in_project,
                )
            })
            .collect();
        assert_eq!(
            actual,
            [
                ("Parent", 0, None, false, true),
                ("Child", 1, None, false, false),
                ("Grandchild", 2, Some(1000), true, false),
                ("Sibling", 1, Some(850), true, false),
                ("Other root", 0, Some(900), true, false),
                ("Other project", 0, Some(945), true, true),
            ]
        );
    }

    #[tokio::test]
    async fn activity_groups_exact_folders_and_breaks_ties_by_title_and_identity() {
        let (mut browser, _) = fixture().await;
        for (id, title, cwd) in [
            ("second", "same", Some("/a/Sketches")),
            ("first", "same", Some("/a/Sketches")),
            ("alpha", "Alpha", Some("/a/Sketches")),
            ("undated", "Aaa", Some("/a/Sketches")),
            ("separate", "A", Some("/b/Sketches")),
            ("unknown1", "z", None),
            ("unknown2", "a", None),
        ] {
            let key = add_session(
                &mut browser,
                id,
                "/unused",
                "/unused",
                "/unused/.git",
                RuntimeStatus::Idle,
                1,
            );
            let mut session = browser.saved_session(&key).unwrap();
            if cwd.is_some() && id != "undated" {
                browser.input_times.insert(key, 10);
            }
            session.title = title.into();
            session.cwd = cwd.map(PathBuf::from);
            session.updated_at += 1;
            browser.apply(Update::Page {
                source: 0,
                generation: browser.generation,
                sessions: vec![session],
                warnings: vec![],
            });
        }
        let rows = rows(&browser, &Default::default());
        let order: Vec<_> = rows
            .iter()
            .map(|r| (r.session.key.native_id.as_str(), r.first_in_project))
            .collect();
        assert_eq!(
            order,
            [
                ("alpha", true),
                ("first", false),
                ("second", false),
                ("undated", false),
                ("separate", true),
                ("unknown2", true),
                ("unknown1", false)
            ]
        );
    }
}
