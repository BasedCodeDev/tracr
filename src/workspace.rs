//! Workspace identity is independent of the directory chosen when opening it.
use crate::{git, project};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    pub root: PathBuf,
    pub selected_path: PathBuf,
    kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Git { common_dir: PathBuf, bare: bool },
    ProjectFolder,
    Folder,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectSetup {
    root: PathBuf,
    repository: Option<PathBuf>,
}

impl Workspace {
    #[cfg(test)]
    pub(crate) fn for_test(root: PathBuf, common_dir: Option<PathBuf>) -> Self {
        let kind = common_dir.map_or(Kind::Folder, |common_dir| Kind::Git {
            common_dir,
            bare: false,
        });
        Self {
            selected_path: root.clone(),
            root,
            kind,
        }
    }

    /// A missing directory leaves the caller in the workspace chooser.
    pub async fn resolve(path: &Path) -> Result<Option<Self>, String> {
        let unavailable = |message| format!("{}: {message}", path.display());
        match fs::metadata(path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(unavailable("Expected a directory".into())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(unavailable(error.to_string())),
        }

        let (root, kind) = match git::resolve_directory(path).await {
            Ok(directory) => {
                let inventory = git::inventory(&directory.common_dir).await?;
                let main = inventory
                    .worktrees
                    .first()
                    .ok_or_else(|| unavailable("Git reported no worktrees".into()))?;
                let kind = Kind::Git {
                    common_dir: directory.common_dir,
                    bare: main.bare,
                };
                (main.path.clone(), kind)
            }
            Err(error) if error.starts_with("fatal: not a git repository") => {
                match nearest_marked_root(path) {
                    Some(root) => (root.to_owned(), Kind::ProjectFolder),
                    None => (path.to_owned(), Kind::Folder),
                }
            }
            Err(error) => return Err(error),
        };
        Ok(Some(Self {
            root,
            selected_path: path.to_owned(),
            kind,
        }))
    }

    pub fn common_dir(&self) -> Option<&Path> {
        match &self.kind {
            Kind::Git { common_dir, .. } => Some(common_dir),
            Kind::ProjectFolder | Kind::Folder => None,
        }
    }

    pub(crate) fn is_project_folder(&self) -> bool {
        self.kind == Kind::ProjectFolder
    }

    pub fn setup_target(&self) -> Option<ProjectSetup> {
        if matches!(self.kind, Kind::Git { bare: true, .. }) {
            return None;
        }
        Some(ProjectSetup {
            root: self.root.clone(),
            repository: self.common_dir().map(Path::to_owned),
        })
    }
}

impl ProjectSetup {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn dismissal_identity(&self) -> &Path {
        self.repository.as_deref().unwrap_or(&self.root)
    }

    pub fn initialized(&self) -> Result<bool, String> {
        project::initialized(&self.root)
    }

    /// Recheck the workspace before writing if it has changed since the prompt opened.
    pub async fn create(&self) -> Result<(), String> {
        let current = Workspace::resolve(&self.root).await?;
        if current
            .and_then(|workspace| workspace.setup_target())
            .as_ref()
            != Some(self)
        {
            return Err("The project location changed. Choose the folder again.".into());
        }
        project::create(&self.root)
    }
}

pub(crate) fn nearest_marked_root(path: &Path) -> Option<&Path> {
    path.ancestors()
        .find(|ancestor| project::initialized(ancestor).unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        browser::{Browser, SourceSpec, Update},
        domain::{ProviderId, SessionKey, SessionSummary, SourceId},
        git_discovery::Outcome,
        project::tests::git_fixture,
        state::{dismiss_project_prompt, project_prompt_dismissed},
    };

    async fn workspace(path: &Path) -> Workspace {
        Workspace::resolve(path).await.unwrap().unwrap()
    }

    async fn browser(sessions: &[(&str, &Path)]) -> Browser {
        let mut browser = Browser::new(vec![SourceSpec::Fixture("unused".into())]);
        let rows = sessions
            .iter()
            .map(|(id, path)| SessionSummary {
                key: SessionKey {
                    provider: ProviderId("codex".into()),
                    source_id: SourceId("workspace-test".into()),
                    native_id: (*id).into(),
                },
                title: (*id).into(),
                cwd: Some(path.to_path_buf()),
                created_at: 1,
                updated_at: 1,
                archived: false,
                can_accept_direct_input: None,
                source_kind: None,
                attached_to_thread_id: None,
                subagent: None,
                git: None,
            })
            .collect();
        browser.apply(Update::Page {
            generation: browser.generation,
            source: 0,
            sessions: rows,
            warnings: vec![],
        });
        for (_, path) in sessions {
            let outcome = match git::resolve_directory(path).await {
                Ok(repository) => Outcome::Repository {
                    repository,
                    root: git::checkout_path(path).await.unwrap(),
                },
                Err(error) if error.starts_with("fatal: not a git repository") => {
                    Outcome::NotRepository
                }
                Err(error) => panic!("{error}"),
            };
            browser.apply_ownership(browser.git_generation, path.to_path_buf(), outcome);
        }
        browser
    }

    fn session_ids(browser: &Browser, workspace: &Workspace, query: &str) -> Vec<String> {
        let mut ids: Vec<_> = browser
            .workspace_sessions(workspace, query)
            .into_iter()
            .map(|session| session.key.native_id)
            .collect();
        ids.sort();
        ids
    }

    #[tokio::test]
    async fn repository_scope_joins_external_worktrees_and_excludes_nested_repositories() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main");
        let main_subdir = main.join("source");
        let outer_worktree = temp.path().join("external-worktree");
        let linked_subdir = outer_worktree.join("source");
        let nested_repo = main.join("independent");
        fs::create_dir_all(&main_subdir).unwrap();
        fs::create_dir(&nested_repo).unwrap();
        git_fixture(&main, &["init"]);
        git_fixture(
            &main,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "--allow-empty",
                "-m",
                "Initial",
            ],
        );
        git_fixture(
            &main,
            &[
                "worktree",
                "add",
                "-b",
                "topic",
                outer_worktree.to_str().unwrap(),
            ],
        );
        fs::create_dir(&linked_subdir).unwrap();
        git_fixture(&nested_repo, &["init"]);

        let main_workspace = workspace(&main_subdir).await;
        let linked_workspace = workspace(&linked_subdir).await;
        let nested_workspace = workspace(&nested_repo).await;
        assert_eq!(main_workspace.root, main);
        assert_eq!(linked_workspace.root, main);
        assert_eq!(linked_workspace.selected_path, linked_subdir);
        assert_eq!(main_workspace.common_dir(), linked_workspace.common_dir());
        assert_ne!(main_workspace.common_dir(), nested_workspace.common_dir());
        assert_eq!(nested_workspace.root, nested_repo);

        let browser = browser(&[
            ("main", &main_subdir),
            ("linked", &linked_subdir),
            ("nested", &nested_repo),
        ])
        .await;
        assert_eq!(
            session_ids(&browser, &linked_workspace, ""),
            ["linked", "main"]
        );
        assert_eq!(session_ids(&browser, &main_workspace, "linked"), ["linked"]);
        assert_eq!(session_ids(&browser, &nested_workspace, ""), ["nested"]);

        let setup = linked_workspace.setup_target().unwrap();
        let main_setup = main_workspace.setup_target().unwrap();
        assert_eq!(setup.root(), main);
        assert!(!setup.initialized().unwrap());
        let state = temp.path().join("state/browser-state.json");
        dismiss_project_prompt(&state, setup.dismissal_identity()).unwrap();
        assert!(project_prompt_dismissed(&state, main_setup.dismissal_identity()).unwrap());
        setup.create().await.unwrap();
        assert!(main_setup.initialized().unwrap());
        assert!(!project::initialized(&outer_worktree).unwrap());
        assert!(!project::initialized(&nested_repo).unwrap());
    }

    #[tokio::test]
    async fn non_git_scope_follows_the_nearest_marker_or_stays_in_the_exact_folder() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("plain");
        let selected = root.join("child");
        let nested = selected.join("nested-project");
        let nested_child = nested.join("child");
        fs::create_dir_all(&nested_child).unwrap();

        let mut browser = browser(&[
            ("root", &root),
            ("child", &selected),
            ("nested", &nested_child),
        ])
        .await;
        let folder = workspace(&root).await;
        if let Some(inherited) = nearest_marked_root(&root) {
            // Checkout-local scratch inherits the enclosing project's marker.
            // Verify that resolution, then establish this fixture's own boundary.
            assert_eq!(folder.root, inherited);
            project::create(&root).unwrap();
            browser.invalidate_workspace_membership();
        } else {
            let child_setup = workspace(&selected).await.setup_target().unwrap();
            assert_eq!(folder.root, root);
            assert_eq!(folder.common_dir(), None);
            let setup = folder.setup_target().unwrap();
            assert_eq!(setup.dismissal_identity(), root);
            let state = temp.path().join("state/browser-state.json");
            dismiss_project_prompt(&state, setup.dismissal_identity()).unwrap();
            assert!(!project_prompt_dismissed(&state, child_setup.dismissal_identity()).unwrap());
            assert_eq!(session_ids(&browser, &folder, ""), ["root"]);
            setup.create().await.unwrap();
            assert!(child_setup.create().await.is_err());
            assert!(!project::initialized(&selected).unwrap());
        }

        let parent_project = workspace(&selected).await;
        assert_eq!(parent_project.root, root);
        assert_eq!(parent_project.selected_path, selected);
        assert_eq!(
            session_ids(&browser, &parent_project, ""),
            ["child", "nested", "root"]
        );
        project::create(&nested).unwrap();
        browser.invalidate_workspace_membership();

        let nested_project = workspace(&nested_child).await;
        assert_eq!(nested_project.root, nested);
        assert_eq!(
            session_ids(&browser, &parent_project, ""),
            ["child", "root"]
        );
        assert_eq!(session_ids(&browser, &nested_project, ""), ["nested"]);
        assert!(
            Workspace::resolve(&root.join("missing"))
                .await
                .unwrap()
                .is_none()
        );
    }
}
