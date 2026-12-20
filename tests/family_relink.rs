//! Native acceptance driven by the synthetic Codex family fixture.
use std::{env, fs, path::PathBuf};
use tracr::{
    config::SourceConfig,
    domain::{ProviderId, SessionKey, SourceId},
    family_child::{self, ChildPhase},
    family_relink, move_session,
    providers::{SessionProvider, codex::CodexProvider},
};

#[tokio::test]
#[ignore = "Run through the disposable family relink acceptance script"]
async fn native_family_relink() {
    let binary = PathBuf::from(env::var_os("TRACR_TEST_CODEX").unwrap());
    let mut source = SourceConfig {
        id: SourceId("fixture".into()),
        home: env::var_os("CODEX_HOME").unwrap().into(),
    };
    let root = PathBuf::from(env::var_os("TRACR_TEST_FAMILY_ROOT").unwrap());
    let target = PathBuf::from(env::var_os("TRACR_TEST_FAMILY_TARGET").unwrap());
    let mode = env::var("TRACR_TEST_FAMILY_MODE").unwrap();
    if mode == "side-recovery" {
        source.id = tracr::config::source_id(&ProviderId("codex".into()), &source.home);
    }
    let key = SessionKey {
        provider: ProviderId("codex".into()),
        source_id: source.id.clone(),
        native_id: env::var(
            if matches!(mode.as_str(), "parent" | "recovery" | "cli-recovery") {
                "TRACR_TEST_FAMILY_PARENT"
            } else if mode == "side-recovery" {
                "TRACR_TEST_FAMILY_SIDE"
            } else {
                "TRACR_TEST_FAMILY_CHILD"
            },
        )
        .unwrap(),
    };
    if mode == "parent" || mode == "cli-recovery" {
        let cli = || {
            let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_tracr"));
            cmd.arg("--codex-bin")
                .arg(&binary)
                .arg("--codex-home")
                .arg(&source.home);
            cmd
        };
        let side = env::var("TRACR_TEST_FAMILY_SIDE").unwrap();
        for dry_run in [true, false] {
            let mut cmd = cli();
            cmd.arg("move-session")
                .arg(&key.native_id)
                .arg(&target)
                .arg("--family")
                .arg("--from")
                .arg(root.join("old"));
            if dry_run {
                cmd.arg("--dry-run");
            }
            let output = cmd.output().unwrap();
            assert!(output.status.success(), "{output:?}");
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["status"], if dry_run { "preview" } else { "moved" });
            assert!(report["family_review"].as_str().unwrap().contains(&side));
            let list = cli()
                .args(["list", "--json", "--include-archived"])
                .output()
                .unwrap();
            assert!(list.status.success(), "{list:?}");
            let data: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
            let chat = data["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["key"]["native_id"] == side)
                .unwrap();
            assert_eq!(
                chat["cwd"],
                if dry_run {
                    root.join("old")
                } else {
                    target.clone()
                }
                .to_str()
                .unwrap()
            );
        }
        if mode == "cli-recovery" {
            // Lose the last side chat resume acknowledgement in this disposable
            // home. No final archive restoration has been acknowledged yet.
            let path = PathBuf::from(env::var_os("XDG_STATE_HOME").unwrap())
                .join("tracr/family-relink.json");
            let mut journal: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(journal["finished"], true);
            let id = journal["operation_id"].as_str().unwrap().to_owned();
            journal["finished"] = false.into();
            let entries = journal["entries"].as_array_mut().unwrap();
            assert_eq!(entries.len(), 16);
            for e in entries.iter_mut() {
                e["complete"] = false.into();
                if e["operation"].get("Child").is_some() {
                    e["phase"] = "Verified".into();
                }
            }
            let last = entries.last_mut().unwrap();
            assert_eq!(last["member"]["relation"], "Attached");
            last["phase"] = "Resuming".into();
            last["moved"] = false.into();
            let bytes = serde_json::to_vec(&journal).unwrap();
            fs::write(&path, &bytes).unwrap();
            let recover = |args: &[&str]| {
                let output = cli().arg("recover").args(args).output().unwrap();
                assert!(output.status.success(), "recover {}: {output:?}", args[0]);
                serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
            };
            let blocked = || {
                cli()
                    .arg("move-session")
                    .arg(&key.native_id)
                    .arg(&target)
                    .arg("--dry-run")
                    .output()
                    .unwrap()
            };
            let rejection = blocked();
            assert!(!rejection.status.success());
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&rejection.stdout).unwrap()["recovery"]
                    ["operation_ids"][0],
                id
            );
            assert_eq!(recover(&["list"])["operations"][0]["moved"], 15);
            let preview = recover(&["preview", &id]);
            assert_eq!(fs::read(&path).unwrap(), bytes);
            let token = preview["review_token"].as_str().unwrap();
            journal["revision"] = (journal["revision"].as_u64().unwrap() + 1).into();
            let changed = serde_json::to_vec(&journal).unwrap();
            fs::write(&path, &changed).unwrap();
            let stale = cli()
                .args(["recover", "resume", &id, "--review", token])
                .output()
                .unwrap();
            assert!(!stale.status.success());
            assert!(String::from_utf8_lossy(&stale.stdout).contains("review changed"));
            assert_eq!(fs::read(&path).unwrap(), changed);
            let fresh = recover(&["preview", &id]);
            let done = recover(&[
                "resume",
                &id,
                "--review",
                fresh["review_token"].as_str().unwrap(),
            ]);
            assert_eq!(done["status"], "recovered");
            assert_eq!(recover(&["list"])["operations"], serde_json::json!([]));
            assert!(blocked().status.success());
        }
        return;
    }
    if mode == "busy-parent" {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_tracr"))
            .arg("--codex-bin")
            .arg(&binary)
            .arg("--codex-home")
            .arg(&source.home)
            .arg("move-session")
            .arg(env::var("TRACR_TEST_FAMILY_PARENT").unwrap())
            .arg(&target)
            .arg("--family")
            .arg("--live")
            .output()
            .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["status"], "rejected", "{report}");
        assert!(
            report["error"].as_str().unwrap().contains("active work"),
            "{report}"
        );
        return;
    }
    let provider = CodexProvider::connect(&binary, source.clone())
        .await
        .unwrap();
    let mut selected = provider.read(&key).await.unwrap().unwrap();
    provider.close().await;
    selected.archived = env::var("TRACR_TEST_FAMILY_ARCHIVED").as_deref() == Ok("1");
    let state = root.join("tracr-family-state");
    if mode == "parent-turn-recovery" {
        let journal = fs::read(state.join("family-relink.json")).unwrap();
        let plan = family_relink::review_recovery(
            &binary,
            &source,
            &state,
            serde_json::from_slice(&journal).unwrap(),
        )
        .await
        .unwrap();
        family_relink::execute(&binary, &source, &state, plan, true)
            .await
            .unwrap();
        return;
    }
    let plan = family_relink::preview(&binary, &source, &state, &selected, &target)
        .await
        .unwrap();
    if mode == "side-recovery" {
        // Interrupted after unarchive, with the idle side chat open at its old path.
        let mut journal = serde_json::to_value(plan).unwrap();
        journal["revision"] = 1.into();
        journal["entries"][0]["phase"] = "Resuming".into();
        let path =
            PathBuf::from(env::var_os("XDG_STATE_HOME").unwrap()).join("tracr/family-relink.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_vec(&journal).unwrap()).unwrap();
        let id = journal["operation_id"].as_str().unwrap();
        let recover = |args: &[&str]| {
            let output = std::process::Command::new(env!("CARGO_BIN_EXE_tracr"))
                .arg("--codex-bin")
                .arg(&binary)
                .arg("--codex-home")
                .arg(&source.home)
                .arg("recover")
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
        };
        let preview = recover(&["preview", id]);
        assert_eq!(preview["operation"]["members"][0]["phase"], "Reviewed");
        let done = recover(&[
            "resume",
            id,
            "--review",
            preview["review_token"].as_str().unwrap(),
        ]);
        assert_eq!(done["status"], "recovered");
        return;
    }
    if mode == "parent-turn" {
        let err = family_relink::execute(&binary, &source, &state, plan, false)
            .await
            .unwrap_err();
        assert!(err.contains("Native directory differs"), "{err}");
        return;
    }
    assert_eq!(plan.destination(), target);
    if matches!(mode.as_str(), "active" | "child-recovery") {
        assert!(plan.review_text().contains("Stop turn "));
    }
    if matches!(mode.as_str(), "parent" | "recovery") {
        assert!(plan.review_text().contains("Side chat"));
    } else {
        let parent = env::var("TRACR_TEST_FAMILY_PARENT").unwrap();
        assert!(plan.review_text().contains(&format!(
            "Destination from parent {parent}: {}",
            target.display()
        )));
    }
    let recovering = mode.ends_with("recovery");
    let journal_path = state.join("family-relink.json");
    let plan = if mode == "recovery" {
        // Simulate losing the family checkpoint after the root's native move committed.
        let report = move_session::run(
            &binary,
            vec![source.clone()],
            &state,
            move_session::Request {
                id: key.native_id.clone(),
                target: target.clone(),
                from: selected.cwd.clone(),
                family: false,
                live: false,
                dry_run: false,
                end_clients: None,
                stop_blockers: None,
            },
        )
        .await;
        assert!(report.success(), "{:?}", report.error);
        let mut journal = serde_json::to_value(plan).unwrap();
        journal["revision"] = 1.into();
        fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
        family_relink::review_recovery(
            &binary,
            &source,
            &state,
            serde_json::from_value(journal).unwrap(),
        )
        .await
        .unwrap()
    } else if mode == "child-recovery" {
        let mut journal = serde_json::to_value(plan).unwrap();
        let review =
            serde_json::from_value(journal["entries"][0]["operation"]["Child"]["review"].clone())
                .unwrap();
        let result =
            family_child::execute(&binary, &source, &review, ChildPhase::Reviewed, |phase| {
                if phase == ChildPhase::Unarchiving {
                    return Err("simulated interruption after archive".into());
                }
                journal["entries"][0]["phase"] = serde_json::to_value(phase).unwrap();
                journal["revision"] = (journal["revision"].as_u64().unwrap() + 1).into();
                fs::write(&journal_path, serde_json::to_vec(&journal).unwrap())
                    .map_err(|e| e.to_string())
            })
            .await;
        assert_eq!(result.unwrap_err(), "simulated interruption after archive");
        let saved = serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
        family_relink::review_recovery(&binary, &source, &state, saved)
            .await
            .unwrap()
    } else {
        plan
    };
    family_relink::execute(&binary, &source, &state, plan, recovering)
        .await
        .unwrap();
    if recovering {
        // Replay a crash in final verification after all native writes completed.
        let mut journal: serde_json::Value =
            serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
        journal["finished"] = false.into();
        journal["entries"][0]["complete"] = false.into();
        fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
        let plan = family_relink::review_recovery(
            &binary,
            &source,
            &state,
            serde_json::from_value(journal).unwrap(),
        )
        .await
        .unwrap();
        family_relink::execute(&binary, &source, &state, plan, true)
            .await
            .unwrap();
    }
}
