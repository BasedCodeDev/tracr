#[path = "support/codex_version.rs"]
mod codex_version;

use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tracr::{
    domain::SourceId,
    folder_move::{self, Outcome, Source},
};

fn source(root: &Path, index: usize, cwd: &Path, archived: bool) -> Source {
    let home = root.join(format!("codex-{index}"));
    fs::create_dir(&home).unwrap();
    fs::write(
        home.join("native.json"),
        json!({"cwd":cwd,"archived":archived,"profile":":workspace"}).to_string(),
    )
    .unwrap();
    Source {
        binary: Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/app-server/relink_fake.py"),
        home,
        id: SourceId(format!("source-{index}")),
    }
}
fn change(source: &Source, key: &str, value: Value) {
    let path = source.home.join("native.json");
    let mut data: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    data[key] = value;
    fs::write(path, data.to_string()).unwrap();
}
fn read(source: &Source) -> Value {
    serde_json::from_slice(&fs::read(source.home.join("native.json")).unwrap()).unwrap()
}
async fn execute(plan: folder_move::Plan, state: &Path, recovery: bool) -> Outcome {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    folder_move::execute(plan.clone(), state.to_owned(), plan.sources, recovery, tx).await
}
#[tokio::test]
async fn moves_descendants_across_sources_preserves_files_archives_and_recovers() {
    let root = tempfile::tempdir().unwrap();
    let old = root.path().join("old");
    fs::create_dir_all(old.join("sub")).unwrap();
    fs::write(old.join(".hidden"), "content").unwrap();
    std::os::unix::fs::symlink("/external", old.join("link")).unwrap();
    let mut sources = vec![
        source(root.path(), 0, &old, false),
        source(root.path(), 1, &old.join("sub"), true),
    ];
    for (i, source) in sources.iter_mut().enumerate() {
        source.binary = codex_version::wrapper(
            &source.home,
            &source.binary,
            if i == 0 {
                "codex-cli 0.171.0"
            } else {
                "codex-cli 99.0.0"
            },
        );
    }
    let target = root.path().join("new");
    let state = root.path().join("state");
    let plan = folder_move::preview(sources.clone(), old.clone(), target.clone(), &state)
        .await
        .unwrap();
    assert_eq!(plan.entries.len(), 2);
    for source in &sources {
        codex_version::set(&source.binary, "codex-cli 100.0.0");
    }
    let result = execute(plan, &state, false).await;
    assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
    assert!(!old.exists());
    assert_eq!(
        fs::read_to_string(target.join(".hidden")).unwrap(),
        "content"
    );
    assert_eq!(
        fs::read_link(target.join("link")).unwrap(),
        Path::new("/external")
    );
    assert_eq!(read(&sources[0])["cwd"], target.to_str().unwrap());
    assert_eq!(
        read(&sources[1])["cwd"],
        target.join("sub").to_str().unwrap()
    );
    assert_eq!(read(&sources[1])["archived"], true);
    let path = state.join("folder-moves/current.json");
    let mut j: folder_move::Journal = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    j.phase = "verifying".into();
    fs::write(&path, serde_json::to_vec(&j).unwrap()).unwrap();
    for source in &sources {
        codex_version::set(&source.binary, "fail");
    }
    let result = execute(j.plan, &state, true).await;
    assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
    assert!(folder_move::pending(&state).unwrap().is_none());
}
#[tokio::test]
async fn partial_updates_resume_without_renaming_again() {
    let root = tempfile::tempdir().unwrap();
    let old = root.path().join("old");
    fs::create_dir(&old).unwrap();
    let sources = vec![
        source(root.path(), 0, &old, false),
        source(root.path(), 1, &old, true),
    ];
    change(&sources[1], "reject_update", json!(true));
    let target = root.path().join("new");
    let state = root.path().join("state");
    let plan = folder_move::preview(sources.clone(), old.clone(), target.clone(), &state)
        .await
        .unwrap();
    let failed = execute(plan, &state, false).await;
    assert!(matches!(failed, Outcome::Failed { recovery: true, .. }));
    assert!(target.is_dir());
    assert!(!old.exists());
    assert_eq!(read(&sources[0])["cwd"], target.to_str().unwrap());
    assert_eq!(read(&sources[1])["cwd"], old.to_str().unwrap());
    assert_eq!(read(&sources[1])["archived"], true);
    change(&sources[1], "reject_update", json!(false));
    let j = folder_move::pending(&state).unwrap().unwrap();
    let result = execute(j.plan, &state, true).await;
    assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
    assert_eq!(read(&sources[1])["cwd"], target.to_str().unwrap());
}
#[tokio::test]
async fn unsupported_and_stale_sessions_block_before_files_move() {
    for scenario in ["profile", "stale", "locked"] {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("old");
        fs::create_dir(&old).unwrap();
        let sources = vec![source(root.path(), 0, &old, false)];
        let state = root.path().join("state");
        let target = root.path().join("new");
        if scenario == "profile" {
            change(&sources[0], "profile", json!("custom"));
            assert!(
                folder_move::preview(sources, old.clone(), target.clone(), &state)
                    .await
                    .is_err()
            );
        } else {
            let plan = folder_move::preview(sources.clone(), old.clone(), target.clone(), &state)
                .await
                .unwrap();
            let _lock = if scenario == "locked" {
                use std::os::fd::AsRawFd;
                let f = fs::File::create(sources[0].home.join("writer.lock")).unwrap();
                assert_eq!(
                    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                    0
                );
                Some(f)
            } else {
                change(&sources[0], "cwd", json!(root.path().join("elsewhere")));
                None
            };
            assert!(matches!(
                execute(plan, &state, false).await,
                Outcome::Failed { .. }
            ));
        }
        assert!(old.exists());
        assert!(!target.exists());
    }
}
#[tokio::test]
async fn zero_sessions_collisions_symlinks_and_protected_storage() {
    let root = tempfile::tempdir().unwrap();
    let old = root.path().join("old");
    fs::create_dir(&old).unwrap();
    let target = root.path().join("new");
    let state = root.path().join("state");
    assert!(
        folder_move::preview(vec![], old.clone(), old.join("child"), &state)
            .await
            .is_err()
    );
    assert!(
        folder_move::preview(vec![], old.clone(), target.clone(), &old.join("state"))
            .await
            .is_err()
    );
    let alias = root.path().join("alias");
    std::os::unix::fs::symlink(&old, &alias).unwrap();
    assert!(
        folder_move::preview(vec![], alias, target.clone(), &state)
            .await
            .is_err()
    );
    let plan = folder_move::preview(vec![], old.clone(), target.clone(), &state)
        .await
        .unwrap();
    fs::create_dir(&target).unwrap();
    assert!(matches!(
        execute(plan, &state, false).await,
        Outcome::Failed {
            recovery: false,
            ..
        }
    ));
    fs::remove_dir(&target).unwrap();
    let plan = folder_move::preview(vec![], old.clone(), target.clone(), &state)
        .await
        .unwrap();
    let result = execute(plan, &state, false).await;
    assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
    assert!(target.exists());
    assert!(!old.exists());
    assert!(folder_move::destination(root.path(), "../escape").is_err());
}
#[tokio::test]
#[ignore = "Disposable native fixture, invoked by scripts/check_codex_folder_move.py"]
async fn native_folder_move() {
    let root = PathBuf::from(std::env::var_os("TRACR_FOLDER_FIXTURE").unwrap());
    let source = Source {
        binary: std::env::var_os("TRACR_FOLDER_CODEX").unwrap().into(),
        home: root.join("codex"),
        id: SourceId("native".into()),
    };
    let state = root.join("state-tracr");
    let plan = folder_move::preview(vec![source], root.join("old"), root.join("moved"), &state)
        .await
        .unwrap();
    let attached = std::env::var("TRACR_FOLDER_ATTACHED").as_deref() == Ok("1");
    assert_eq!(plan.entries.len(), 2 + usize::from(attached));
    let scenario = std::env::var("TRACR_FOLDER_SCENARIO").unwrap_or_default();
    if scenario == "locked" {
        let result = execute(plan, &state, false).await;
        assert!(matches!(result, Outcome::Failed { .. }), "{result:?}");
        assert!(root.join("old").is_dir());
        assert!(!root.join("moved").exists());
        return;
    }
    if scenario == "interrupted" {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(folder_move::execute(
            plan.clone(),
            state.clone(),
            plan.sources.clone(),
            false,
            tx,
        ));
        while let Some(message) = rx.recv().await {
            if message.starts_with("Updating session 1/") {
                task.abort();
                break;
            }
        }
        let _ = task.await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(root.join("moved").is_dir());
        let j = folder_move::pending(&state)
            .unwrap()
            .expect("unfinished move");
        let result = execute(j.plan, &state, true).await;
        assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
    } else {
        let result = execute(plan, &state, false).await;
        assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
    }
    let path = state.join("folder-moves/current.json");
    let mut j: folder_move::Journal = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    j.phase = "verifying".into();
    fs::write(&path, serde_json::to_vec(&j).unwrap()).unwrap();
    let result = execute(j.plan, &state, true).await;
    assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
}

#[tokio::test]
async fn rename_before_first_update_recovers_and_refuses_replaced_directory() {
    let root = tempfile::tempdir().unwrap();
    let old = root.path().join("old");
    fs::create_dir(&old).unwrap();
    let sources = vec![source(root.path(), 0, &old, false)];
    let state = root.path().join("state");
    let target = root.path().join("new");
    change(&sources[0], "reject_update", json!(true));
    let plan = folder_move::preview(sources.clone(), old.clone(), target.clone(), &state)
        .await
        .unwrap();
    assert!(matches!(
        execute(plan, &state, false).await,
        Outcome::Failed { recovery: true, .. }
    ));
    assert_eq!(read(&sources[0])["cwd"], old.to_str().unwrap());
    let j = folder_move::pending(&state).unwrap().unwrap();
    let saved = root.path().join("saved");
    fs::rename(&target, &saved).unwrap();
    fs::create_dir(&target).unwrap();
    assert!(matches!(
        execute(j.plan.clone(), &state, true).await,
        Outcome::Failed { recovery: true, .. }
    ));
    assert_eq!(read(&sources[0])["cwd"], old.to_str().unwrap());
    fs::remove_dir(&target).unwrap();
    fs::rename(&saved, &target).unwrap();
    change(&sources[0], "reject_update", json!(false));
    let result = execute(j.plan, &state, true).await;
    assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
}

#[tokio::test]
async fn cross_filesystem_and_busy_coordinator_are_rejected() {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
    let root = tempfile::tempdir().unwrap();
    let old = root.path().join("old");
    fs::create_dir(&old).unwrap();
    let state = root.path().join("state");
    fs::create_dir(&state).unwrap();
    if let Ok(meta) = fs::metadata("/dev/shm") {
        if meta.dev() != fs::metadata(&old).unwrap().dev() {
            let target =
                Path::new("/dev/shm").join(format!("tracr-no-create-{}", std::process::id()));
            let error = folder_move::preview(vec![], old.clone(), target, &state)
                .await
                .unwrap_err();
            assert!(error.contains("filesystems"));
        }
    }
    let plan = folder_move::preview(vec![], old.clone(), root.path().join("new"), &state)
        .await
        .unwrap();
    let guard = fs::File::create(state.join("relocation.lock")).unwrap();
    assert_eq!(
        unsafe { libc::flock(guard.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    assert!(matches!(
        execute(plan, &state, false).await,
        Outcome::Failed {
            recovery: false,
            ..
        }
    ));
    assert!(old.exists());
}

#[test]
fn destination_input_distinguishes_nesting_from_rename() {
    let root = tempfile::tempdir().unwrap();
    let old = root.path().join("项目 old");
    let parent = root.path().join("archive");
    std::fs::create_dir(&old).unwrap();
    std::fs::create_dir(&parent).unwrap();
    let resolve = |input: &str| folder_move::resolve_destination(input, &old, root.path());
    assert_eq!(resolve("archive/").unwrap(), parent.join("项目 old"));
    assert_eq!(
        resolve("archive/new name").unwrap(),
        parent.join("new name")
    );
    assert_eq!(resolve("renamed").unwrap(), root.path().join("renamed"));
    assert_eq!(
        resolve("/").unwrap(),
        std::path::Path::new("/").join("项目 old")
    );
    assert_eq!(
        resolve(&format!("{}/", parent.display())).unwrap(),
        parent.join("项目 old")
    );
    // Existing destinations remain exact; preview rejects them instead of nesting.
    assert_eq!(resolve("archive").unwrap(), parent);
    assert!(resolve("").is_err());
    assert!(resolve("missing/new").is_err());
    assert!(resolve("archive/..").is_err());
    assert!(resolve("archive/.").is_err());
    let home = dirs::home_dir().unwrap();
    assert_eq!(
        resolve("~/").unwrap(),
        std::fs::canonicalize(home).unwrap().join("项目 old")
    );
}

#[tokio::test]
async fn moves_relative_worktrees_and_their_descendant_sessions() {
    use std::process::Command;
    let temp = tempfile::tempdir().unwrap();
    let old = temp.path().join("project");
    fs::create_dir(&old).unwrap();
    let git = |path: &Path, args: &[&str]| {
        let result = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    git(&old, &["init", "-q"]);
    git(
        &old,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "Initial",
        ],
    );
    let context = tracr::worktree_create::context(&old, None).await.unwrap();
    let path = tracr::worktree_create::suggested(&context, "feature");
    let plan = tracr::worktree_create::prepare(context, "feature".into(), path.clone())
        .await
        .unwrap();
    tracr::worktree_create::execute(plan).await.unwrap();
    let sources = vec![
        source(temp.path(), 0, &old, false),
        source(temp.path(), 1, &path, true),
    ];
    let target = temp.path().join("moved");
    let state = temp.path().join("state");
    let plan = folder_move::preview(sources.clone(), old, target.clone(), &state)
        .await
        .unwrap();
    assert_eq!(plan.entries.len(), 2);
    let outcome = execute(plan, &state, false).await;
    assert!(matches!(outcome, Outcome::Complete(_)), "{outcome:?}");
    assert_eq!(read(&sources[0])["cwd"], target.to_str().unwrap());
    assert_eq!(
        read(&sources[1])["cwd"],
        target.join(".worktrees/feature").to_str().unwrap()
    );
    assert_eq!(read(&sources[1])["archived"], true);
    assert_eq!(
        git(
            &target.join(".worktrees/feature"),
            &["branch", "--show-current"]
        )
        .trim(),
        "feature"
    );
    let listing = git(&target, &["worktree", "list", "--porcelain"]);
    assert!(!listing.contains("prunable"));
    assert!(listing.contains(target.join(".worktrees/feature").to_str().unwrap()));
}

#[tokio::test]
async fn folder_moves_apply_transcript_effects_after_native_verification() {
    use tracr::{
        capture::{Enrollment, Store, ensure_transcript_dir},
        domain::{ProviderId, SessionKey},
        project::Checkout,
        transcript::Transcript,
    };

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let checkout = root.join("checkout");
    let sibling = root.join("sibling");
    let old = checkout.join("original");
    fs::create_dir_all(&old).unwrap();
    fs::create_dir(&sibling).unwrap();
    let state = root.join("state");
    let source = source(root, 0, &old, false);
    let key = SessionKey {
        provider: ProviderId("codex".into()),
        source_id: source.id.clone(),
        native_id: "session".into(),
    };
    let store = Store::new(&state);
    let snapshot = |directory: &Path| {
        let output = std::process::Command::new("git")
            .current_dir(directory)
            .args(["ls-files", "--stage"])
            .output()
            .unwrap();
        assert!(output.status.success());
        output.stdout
    };
    for directory in [&checkout, &sibling] {
        fs::write(directory.join("staged"), "staged before move\n").unwrap();
        for args in [&["init", "-q"][..], &["add", "staged"][..]] {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(directory)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        Checkout::resolve(directory)
            .await
            .unwrap()
            .unwrap()
            .create()
            .unwrap();
    }
    let index = [snapshot(&checkout), snapshot(&sibling)];
    let id = "a".repeat(32);
    let parent_id = Some("b".repeat(32));
    let enrollment: Enrollment = serde_json::from_value(json!({
        "root": checkout, "id": id, "source_commit": null,
        "working_directory": "original", "parent_id": parent_id,
        "eligible_turns": ["observed"]
    }))
    .unwrap();
    store.lock(&key).unwrap().save(&enrollment).unwrap();
    let contents = Transcript {
        id,
        source_commit: None,
        working_directory: "original".into(),
        parent_id,
        entries: vec![],
    }
    .render()
    .unwrap();
    ensure_transcript_dir(&checkout).unwrap();
    let transcript = enrollment.path();
    fs::write(&transcript, &contents).unwrap();

    let inside = checkout.join("inside");
    let plan = folder_move::preview(vec![source.clone()], old, inside.clone(), &state)
        .await
        .unwrap();
    assert!(
        plan.entries[0]
            .session
            .transcript
            .as_ref()
            .unwrap()
            .description()
            .contains("Keep the transcript")
    );
    let result = execute(plan, &state, false).await;
    assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
    assert_eq!(
        store.lock(&key).unwrap().read().unwrap(),
        Some(enrollment.clone())
    );
    assert_eq!(fs::read_to_string(&transcript).unwrap(), contents);

    let linked = sibling.join("linked");
    let plan = folder_move::preview(vec![source.clone()], inside, linked.clone(), &state)
        .await
        .unwrap();
    assert!(
        plan.entries[0]
            .session
            .transcript
            .as_ref()
            .unwrap()
            .description()
            .contains("Move transcript")
    );
    change(&source, "reject_update", json!(true));
    let result = execute(plan, &state, false).await;
    assert!(
        matches!(result, Outcome::Failed { recovery: true, .. }),
        "{result:?}"
    );
    assert_eq!(fs::read_to_string(&transcript).unwrap(), contents);
    let mut moved = enrollment;
    moved.root = sibling.clone();
    assert!(!moved.path().exists());
    assert!(linked.is_dir());
    change(&source, "reject_update", json!(false));

    // Simulate a verified copy already on disk when the last run was interrupted.
    ensure_transcript_dir(&sibling).unwrap();
    fs::write(moved.path(), &contents).unwrap();
    let plan = folder_move::pending(&state).unwrap().unwrap().plan;
    let result = execute(plan, &state, true).await;
    assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
    assert_eq!(
        store.lock(&key).unwrap().read().unwrap(),
        Some(moved.clone())
    );
    assert_eq!(fs::read_to_string(moved.path()).unwrap(), contents);
    assert!(!transcript.exists());

    let outside = root.join("outside");
    let plan = folder_move::preview(vec![source.clone()], linked, outside.clone(), &state)
        .await
        .unwrap();
    assert!(
        plan.entries[0]
            .session
            .transcript
            .as_ref()
            .unwrap()
            .description()
            .contains("Remove the working-tree transcript")
    );
    change(&source, "reject_update", json!(true));
    let result = execute(plan, &state, false).await;
    assert!(
        matches!(result, Outcome::Failed { recovery: true, .. }),
        "{result:?}"
    );
    assert_eq!(fs::read_to_string(moved.path()).unwrap(), contents);
    change(&source, "reject_update", json!(false));
    let plan = folder_move::pending(&state).unwrap().unwrap().plan;
    let result = execute(plan, &state, true).await;
    assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
    assert!(!moved.path().exists());
    assert!(store.lock(&key).unwrap().read().unwrap().is_none());
    assert_eq!(read(&source)["cwd"], outside.to_str().unwrap());
    assert_eq!([snapshot(&checkout), snapshot(&sibling)], index);
}

#[tokio::test]
async fn relative_linked_checkout_move_repairs_registration_and_recovers() {
    use std::process::Command;
    use tracr::{
        capture::{Enrollment, Store, ensure_transcript_dir},
        domain::{ProviderId, SessionKey},
        project::Checkout,
        transcript::Transcript,
    };

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let primary = root.join("primary");
    let old = primary.join("linked");
    let new_parent = root.join("different/depth");
    let target = new_parent.join("renamed");
    let unrelated = root.join("unrelated");
    fs::create_dir_all(&new_parent).unwrap();
    fs::create_dir(&primary).unwrap();
    let git = |cwd: &Path, args: &[&str]| {
        let result = Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    git(&primary, &["init", "-q"]);
    git(
        &primary,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "Initial",
        ],
    );
    git(
        &primary,
        &[
            "worktree",
            "add",
            "--relative-paths",
            "-qb",
            "linked",
            old.to_str().unwrap(),
            "HEAD",
        ],
    );
    git(
        &primary,
        &[
            "worktree",
            "add",
            "--no-relative-paths",
            "-qb",
            "unrelated",
            unrelated.to_str().unwrap(),
            "HEAD",
        ],
    );
    fs::write(unrelated.join("staged"), "unrelated fixture").unwrap();
    git(&unrelated, &["add", "staged"]);
    let unrelated_snapshot = || {
        [
            fs::read(unrelated.join(".git")).unwrap(),
            fs::read(primary.join(".git/worktrees/unrelated/gitdir")).unwrap(),
            fs::read(primary.join(".git/worktrees/unrelated/index")).unwrap(),
        ]
    };
    let unaffected = unrelated_snapshot();
    assert!(unaffected[0].starts_with(b"gitdir: /"));
    Checkout::resolve(&old)
        .await
        .unwrap()
        .unwrap()
        .create()
        .unwrap();
    fs::write(old.join("staged"), "index fixture").unwrap();
    git(&old, &["add", "staged"]);
    let index = git(&old, &["ls-files", "--stage"]);
    let backlink = primary.join(".git/worktrees/linked/gitdir");
    let original_backlink = fs::read_to_string(&backlink).unwrap();
    let source = source(root, 0, &old, false);
    let state = root.join("state");
    let key = SessionKey {
        provider: ProviderId("codex".into()),
        source_id: source.id.clone(),
        native_id: "session".into(),
    };
    let store = Store::new(&state);
    let id = "a".repeat(32);
    let enrollment: Enrollment = serde_json::from_value(json!({
        "root": old, "id": id, "source_commit": null, "working_directory": ".",
        "parent_id": null, "eligible_turns": ["observed"],
    }))
    .unwrap();
    store.lock(&key).unwrap().save(&enrollment).unwrap();
    let contents = Transcript {
        id,
        source_commit: None,
        working_directory: ".".into(),
        parent_id: None,
        entries: vec![],
    }
    .render()
    .unwrap();
    ensure_transcript_dir(&old).unwrap();
    fs::write(enrollment.path(), &contents).unwrap();

    let plan = folder_move::preview(vec![source.clone()], old.clone(), target.clone(), &state)
        .await
        .unwrap();
    change(&source, "reject_update", json!(true));
    let result = execute(plan, &state, false).await;
    assert!(
        matches!(result, Outcome::Failed { recovery: true, .. }),
        "{result:?}"
    );
    assert!(!old.exists());
    assert_eq!(git(&target, &["branch", "--show-current"]).trim(), "linked");
    assert_eq!(git(&target, &["ls-files", "--stage"]), index);
    assert_eq!(
        store.lock(&key).unwrap().read().unwrap(),
        Some(enrollment.clone())
    );
    let mut expected = enrollment;
    expected.root = target.clone();
    assert_eq!(fs::read_to_string(expected.path()).unwrap(), contents);
    assert_eq!(read(&source)["cwd"], old.to_str().unwrap());
    let repaired = git(&primary, &["worktree", "list", "--porcelain"]);
    assert!(repaired.contains(target.to_str().unwrap()));
    assert!(!repaired.contains(old.to_str().unwrap()));
    assert!(!repaired.contains("prunable"));
    assert_eq!(unrelated_snapshot(), unaffected);

    // Simulate a killed Git repair after it updated only the forward pointer.
    fs::write(backlink, original_backlink).unwrap();
    change(&source, "reject_update", json!(false));
    let plan = folder_move::pending(&state).unwrap().unwrap().plan;
    let result = execute(plan, &state, true).await;
    assert!(matches!(result, Outcome::Complete(_)), "{result:?}");
    assert_eq!(
        git(&primary, &["worktree", "list", "--porcelain"]),
        repaired
    );
    assert_eq!(git(&target, &["ls-files", "--stage"]), index);
    assert_eq!(
        store.lock(&key).unwrap().read().unwrap(),
        Some(expected.clone())
    );
    assert_eq!(fs::read_to_string(expected.path()).unwrap(), contents);
    assert_eq!(read(&source)["cwd"], target.to_str().unwrap());
    assert!(
        fs::read_to_string(target.join(".git"))
            .unwrap()
            .starts_with("gitdir: ../")
    );
}
