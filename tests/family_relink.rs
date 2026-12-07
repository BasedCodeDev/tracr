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
    let source = SourceConfig {
        id: SourceId("fixture".into()),
        home: env::var_os("CODEX_HOME").unwrap().into(),
    };
    let root = PathBuf::from(env::var_os("TRACR_TEST_FAMILY_ROOT").unwrap());
    let target = PathBuf::from(env::var_os("TRACR_TEST_FAMILY_TARGET").unwrap());
    let mode = env::var("TRACR_TEST_FAMILY_MODE").unwrap();
    let key = SessionKey {
        provider: ProviderId("codex".into()),
        source_id: source.id.clone(),
        native_id: env::var(if matches!(mode.as_str(), "parent" | "recovery") {
            "TRACR_TEST_FAMILY_PARENT"
        } else {
            "TRACR_TEST_FAMILY_CHILD"
        })
        .unwrap(),
    };
    let provider = CodexProvider::connect(&binary, source.clone())
        .await
        .unwrap();
    let mut selected = provider.read(&key).await.unwrap().unwrap();
    provider.close().await;
    selected.archived = env::var("TRACR_TEST_FAMILY_ARCHIVED").as_deref() == Ok("1");
    let state = root.join("tracr-family-state");
    let plan = family_relink::preview(&binary, &source, &state, &selected, &target)
        .await
        .unwrap();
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
                live: false,
                dry_run: false,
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
