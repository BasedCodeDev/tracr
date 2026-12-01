use serde_json::{Value, json};
use std::{path::Path, process::Command};

fn run(root: &Path, homes: &[&Path], id: &str, extra: &[&str]) -> (i32, Value) {
    run_binary(root, homes, id, extra, "relink_fake.py")
}
fn run_binary(
    root: &Path,
    homes: &[&Path],
    id: &str,
    extra: &[&str],
    binary: &str,
) -> (i32, Value) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tracr"));
    command
        .current_dir(root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .arg("--codex-bin")
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/app-server")
                .join(binary),
        );
    for home in homes {
        command.arg("--codex-home").arg(home);
    }
    if homes[0].ends_with("missing-agent") {
        command.env("TRACR_TEST_VERSION_QUERY_FAIL", "1");
    }
    let output = command
        .arg("move-session")
        .arg(id)
        .arg(root.join("new"))
        .args(extra)
        .output()
        .unwrap();
    let value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.code().unwrap(), value)
}
fn home(root: &Path, name: &str, extra: Value) -> std::path::PathBuf {
    let home = root.join(name);
    std::fs::create_dir(&home).unwrap();
    let mut state = json!({"cwd":root.join("old")});
    state
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    std::fs::write(home.join("native.json"), state.to_string()).unwrap();
    home
}
fn setup() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    for dir in ["old", "new"] {
        std::fs::create_dir(temp.path().join(dir)).unwrap();
    }
    temp
}
#[test]
fn moves_archived_and_unarchived_sessions_and_is_repeatable() {
    for archived in [false, true] {
        let temp = setup();
        let root = temp.path();
        let home = home(root, "codex", json!({"archived":archived}));
        let (code, report) = run(root, &[&home], "session", &["--dry-run"]);
        assert_eq!(code, 0, "{report}");
        assert_eq!(report["status"], "preview");
        let initial: Value =
            serde_json::from_slice(&std::fs::read(home.join("native.json")).unwrap()).unwrap();
        assert_eq!(initial["cwd"], root.join("old").to_str().unwrap());
        let (code, report) = run(
            root,
            &[&home],
            "session",
            &["--from", root.join("old").to_str().unwrap()],
        );
        assert_eq!(code, 0, "{report}");
        assert_eq!(report["status"], "moved");
        let state: Value =
            serde_json::from_slice(&std::fs::read(home.join("native.json")).unwrap()).unwrap();
        assert_eq!(state["cwd"], root.join("new").to_str().unwrap());
        assert_eq!(state["archived"], archived);
        assert_eq!(
            run(root, &[&home], "session", &[]).1["status"],
            "already_at_destination"
        );
        assert!(root.join("old").is_dir());
    }
}
#[test]
fn rejects_ambiguous_missing_and_stale_selection_without_updates() {
    let temp = setup();
    let root = temp.path();
    let a = home(root, "a", json!({}));
    let b = home(root, "b", json!({}));
    for (homes, id, flags) in [
        (vec![a.as_path(), b.as_path()], "session", vec![]),
        (vec![a.as_path()], "missing", vec![]),
        (vec![a.as_path()], "session", vec!["--from", "/wrong"]),
    ] {
        let (code, report) = run(root, &homes, id, &flags);
        assert_eq!(code, 1, "{report}");
        assert_eq!(report["status"], "rejected");
    }
    assert!(
        !std::fs::read_to_string(a.join("requests.jsonl"))
            .unwrap()
            .contains("thread/settings/update")
    );
}
#[test]
fn live_without_a_shared_daemon_never_falls_back_to_offline_move() {
    let temp = setup();
    let root = temp.path();
    let home = home(root, "codex", json!({}));
    let (code, report) = run(root, &[&home], "session", &["--live"]);
    assert_eq!(code, 1);
    assert_eq!(report["status"], "rejected");
    assert!(report["error"].is_string());
    assert!(report["journal"].is_null());
    assert!(
        !std::fs::read_to_string(home.join("requests.jsonl"))
            .unwrap()
            .contains("thread/settings/update")
    );
}
#[test]
fn default_move_retries_after_an_exclusive_writer_leaves() {
    use std::os::fd::AsRawFd;

    let temp = setup();
    let root = temp.path();
    let home = home(root, "codex", json!({}));
    let old = root.join("old");
    let flags = ["--from", old.to_str().unwrap()];
    let writer = std::fs::File::create(home.join("writer.lock")).unwrap();
    assert_eq!(unsafe { libc::flock(writer.as_raw_fd(), libc::LOCK_EX) }, 0);

    let mut preview = flags.to_vec();
    preview.push("--dry-run");
    let (code, report) = run(root, &[&home], "session", &preview);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["status"], "preview");

    let (code, report) = run(root, &[&home], "session", &flags);
    assert_eq!(code, 1, "{report}");
    assert_eq!(report["status"], "rejected");
    assert!(
        report["error"]
            .as_str()
            .unwrap()
            .contains("has an active writer")
    );
    assert_eq!(
        read_json(&home.join("native.json"))["cwd"],
        old.to_str().unwrap()
    );
    let requests = std::fs::read_to_string(home.join("requests.jsonl")).unwrap();
    assert!(requests.contains("thread/resume"));
    assert!(!requests.contains("thread/settings/update"));

    drop(writer);
    let (code, report) = run(root, &[&home], "session", &flags);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["status"], "moved");
    assert_eq!(
        read_json(&home.join("native.json"))["cwd"],
        root.join("new").to_str().unwrap()
    );
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn default_move_acquires_its_own_writer_when_daemon_has_no_owner() {
    let temp = setup();
    let root = temp.path();
    let home = home(root, "codex", json!({"scenario":"unloaded"}));
    let (code, report) = run_binary(root, &[&home], "session", &[], "live_move_fake.py");
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["status"], "moved");
    let live_requests = std::fs::read_to_string(home.join("live_requests.jsonl")).unwrap();
    assert!(live_requests.contains("thread/loaded/list"));
    assert!(!live_requests.contains("thread/resume"));
    assert!(!live_requests.contains("thread/settings/update"));
    let native_requests = std::fs::read_to_string(home.join("requests.jsonl")).unwrap();
    assert_eq!(native_requests.matches("thread/settings/update").count(), 1);
}

#[test]
fn live_closeout_moves_with_mismatched_or_unavailable_versions() {
    for (scenario, explicit_live) in [
        ("normal", false),
        ("missing-agent", false),
        ("normal", true),
    ] {
        let temp = setup();
        let root = temp.path();
        let home = home(root, scenario, json!({"scenario":scenario}));
        let from = root.join("old");
        let mut flags = vec!["--from", from.to_str().unwrap()];
        if explicit_live {
            flags.push("--live");
        }
        let mut preview = flags.clone();
        preview.push("--dry-run");
        let run =
            |flags: &[&str]| run_binary(root, &[&home], "session", flags, "live_move_fake.py");
        let (code, report) = run(&preview);
        assert_eq!(code, 0, "{scenario}: {report}");
        assert_eq!(report["schema_version"], 1);
        assert_eq!(report["status"], "preview");
        assert!(report["journal"].is_null());
        assert!(
            !std::fs::read_to_string(home.join("live_requests.jsonl"))
                .unwrap()
                .contains("thread/settings/update")
        );

        let (code, report) = run(&flags);
        assert_eq!(code, 0, "{scenario}: {report}");
        assert_eq!(report["status"], "moved");
        assert_eq!(report["destination"], root.join("new").to_str().unwrap());
        assert!(report["error"].is_null());
        let journal: Value =
            serde_json::from_slice(&std::fs::read(report["journal"].as_str().unwrap()).unwrap())
                .unwrap();
        assert_eq!(journal["phase"], "complete");
        let requests = std::fs::read_to_string(home.join("live_requests.jsonl")).unwrap();
        assert_eq!(requests.matches("thread/settings/update").count(), 1);

        let (code, report) = run(&flags);
        assert_eq!(code, 0, "{scenario}: {report}");
        assert_eq!(report["status"], "already_at_destination");
    }
}

#[test]
fn uncertain_live_moves_only_retry_verification() {
    for scenario in ["lost-ack", "update-error", "settings-race"] {
        let temp = setup();
        let root = temp.path();
        let home = home(root, "codex", json!({"scenario":scenario}));
        let old = root.join("old");
        let flags = ["--from", old.to_str().unwrap()];
        let (code, report) = run_binary(root, &[&home], "session", &flags, "live_move_fake.py");
        assert_eq!(code, 1, "{scenario}: {report}");
        assert_eq!(report["status"], "unresolved");
        let journal = Path::new(report["journal"].as_str().unwrap());
        assert_eq!(read_json(journal)["phase"], "updating");

        // Attempt verification with the shared daemon unavailable.
        if scenario == "lost-ack" {
            let path = home.join("native.json");
            let saved_state = read_json(&path);
            let mut stale = saved_state.clone();
            stale["read_cwd"] = json!(old);
            std::fs::write(&path, stale.to_string()).unwrap();
            let (code, retry) = run(root, &[&home], "session", &flags);
            assert_eq!(code, 1, "{retry}");
            assert_eq!(retry["status"], "unresolved");
            assert_eq!(retry["journal"], report["journal"]);
            std::fs::write(&path, saved_state.to_string()).unwrap();

            let (code, preview) = run(
                root,
                &[&home],
                "session",
                &["--from", old.to_str().unwrap(), "--dry-run"],
            );
            assert_eq!(code, 0, "{preview}");
            assert_eq!(preview["status"], "already_at_destination");
            assert_eq!(read_json(journal)["phase"], "updating");
        }
        let (code, retry) = run(root, &[&home], "session", &flags);
        assert_eq!(retry["journal"], report["journal"]);
        if scenario == "lost-ack" {
            assert_eq!(code, 0, "{retry}");
            assert_eq!(retry["status"], "already_at_destination");
            assert_eq!(read_json(journal)["phase"], "complete");
        } else {
            assert_eq!(code, 1, "{retry}");
            assert_eq!(retry["status"], "unresolved");
            assert_eq!(read_json(journal)["phase"], "updating");
        }
        let requests = std::fs::read_to_string(home.join("live_requests.jsonl")).unwrap();
        assert_eq!(requests.matches("thread/settings/update").count(), 1);
        let requests = std::fs::read_to_string(home.join("requests.jsonl")).unwrap();
        assert!(!requests.contains("thread/resume"));
        assert!(!requests.contains("thread/settings/update"));
    }
}

#[test]
fn live_faults_distinguish_preflight_rejection_from_uncertain_writes() {
    for (scenario, error, attempted, changed) in [
        (
            "missing-home",
            "did not report its Codex home",
            false,
            false,
        ),
        ("wrong-home", "different Codex home", false, false),
        ("unloaded", "already loaded", false, false),
        ("extra-root", "Multi-root", false, false),
        (
            "preflight-error",
            "injected missing resume method",
            false,
            false,
        ),
        (
            "update-error",
            "injected missing update method",
            true,
            false,
        ),
        ("lost-ack", "Live directory update failed", true, true),
        ("readback-error", "injected readback failure", true, true),
        ("settings-race", "Settings changed", true, true),
    ] {
        let temp = setup();
        let root = temp.path();
        let home = home(root, "codex", json!({"scenario":scenario}));
        let (code, report) =
            run_binary(root, &[&home], "session", &["--live"], "live_move_fake.py");
        let state: Value =
            serde_json::from_slice(&std::fs::read(home.join("native.json")).unwrap()).unwrap();
        assert_eq!(code, 1, "{scenario}: {report}");
        assert_eq!(report["schema_version"], 1);
        assert_eq!(
            report["status"],
            if attempted { "unresolved" } else { "rejected" },
            "{scenario}: {report}"
        );
        assert!(
            report["error"].as_str().unwrap().contains(error),
            "{scenario}: {report}"
        );
        assert_eq!(
            state["cwd"],
            root.join(if changed { "new" } else { "old" })
                .to_str()
                .unwrap(),
        );
        let requests = std::fs::read_to_string(home.join("live_requests.jsonl")).unwrap();
        assert_eq!(
            requests.contains("thread/settings/update"),
            attempted,
            "{scenario}"
        );
        if attempted {
            let journal: Value = serde_json::from_slice(
                &std::fs::read(report["journal"].as_str().unwrap()).unwrap(),
            )
            .unwrap();
            assert_eq!(journal["phase"], "updating");
        } else {
            assert!(report["journal"].is_null());
        }
    }
}

#[tokio::test]
async fn live_transcript_removal_waits_for_confirmed_native_destination() {
    use tracr::{
        capture,
        config::source_id,
        domain::{ProviderId, SessionKey},
        project::Checkout,
        transcript::Transcript,
    };
    let temp = setup();
    let root = temp.path();
    let old = root.join("old");
    let home = home(root, "codex", json!({"scenario":"lost-ack"}));
    let provider = ProviderId("codex".into());
    let key = SessionKey {
        source_id: source_id(&provider, &home),
        provider,
        native_id: "session".into(),
    };
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(&old)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        output.stdout
    };
    git(&["init", "--quiet"]);
    Checkout::resolve(&old)
        .await
        .unwrap()
        .unwrap()
        .create()
        .unwrap();
    let id = "b".repeat(32);
    let enrollment: capture::Enrollment = serde_json::from_value(json!({
        "root": old, "id": id, "source_commit": null,
        "working_directory": ".", "parent_id": null, "baseline": [],
    }))
    .unwrap();
    let store = capture::Store::new(&root.join("state/tracr"));
    store.lock(&key).unwrap().save(&enrollment).unwrap();
    let file = enrollment.path();
    let contents = Transcript {
        id,
        source_commit: None,
        working_directory: ".".into(),
        parent_id: None,
        entries: vec![],
    }
    .render()
    .unwrap();
    capture::ensure_transcript_dir(&old).unwrap();
    std::fs::write(&file, &contents).unwrap();
    git(&["add", "--", file.to_str().unwrap()]);
    let original_index = git(&["ls-files", "--stage"]);
    let flags = ["--live", "--from", old.to_str().unwrap()];

    let (code, preview) = run_binary(
        root,
        &[&home],
        "session",
        &["--live", "--from", old.to_str().unwrap(), "--dry-run"],
        "live_move_fake.py",
    );
    assert_eq!(code, 0, "{preview}");
    assert!(
        preview["transcript_change"]
            .as_str()
            .unwrap()
            .contains("Remove the working-tree transcript")
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), contents);

    let (code, applied) = run_binary(root, &[&home], "session", &flags, "live_move_fake.py");
    assert_eq!(code, 1, "{applied}");
    assert_eq!(applied["status"], "unresolved");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), contents);
    assert!(store.lock(&key).unwrap().read().unwrap().is_some());

    let (code, retry) = run(root, &[&home], "session", &flags);
    assert_eq!(code, 0, "{retry}");
    assert_eq!(retry["status"], "already_at_destination");
    assert!(!file.exists());
    assert!(store.lock(&key).unwrap().read().unwrap().is_none());
    assert_eq!(git(&["ls-files", "--stage"]), original_index);
}
