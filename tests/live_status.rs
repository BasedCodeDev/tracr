use serde_json::json;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use tracr::{
    browser::{Browser, FolderFilter, FolderStatusCounts, NativeWaiting, SourceSpec, Update},
    config::{SourceConfig, source_id},
    domain::{FolderStatus, ProviderId, RuntimeStatus, SessionKey, SessionSummary},
    providers::codex_live::LiveClient,
};
fn setup(settings: serde_json::Value) -> (tempfile::TempDir, PathBuf, SourceConfig) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("fake.json"), settings.to_string()).unwrap();
    let source = SourceConfig {
        id: source_id(&ProviderId("codex".into()), home.path()),
        home: home.path().to_owned(),
    };
    (
        home,
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/app-server/fake.py"),
        source,
    )
}
#[tokio::test]
async fn passive_snapshot_paginates_maps_status_and_rejects_failures() {
    let (home, binary, source) = setup(json!({"live_threads":{
        "a":{"type":"active","activeFlags":[]},
        "b":{"type":"active","activeFlags":["waitingOnApproval","waitingOnUserInput"]},
        "gone":{"type":"notLoaded"}, "c":{"type":"idle"}, "d":{"type":"systemError"}, "e":{"type":"future"}
    }}));
    let mut client = LiveClient::connect(&binary, source.clone()).await.unwrap();
    let key = |id: &str| SessionKey {
        provider: ProviderId("codex".into()),
        source_id: source.id.clone(),
        native_id: id.into(),
    };
    let status = client.snapshot().await.unwrap();
    assert_eq!(status.len(), 5);
    assert!(!status.contains_key(&key("gone")));
    assert_eq!(status[&key("a")], RuntimeStatus::Running);
    assert_eq!(
        status[&key("b")],
        RuntimeStatus::Waiting {
            approval: true,
            input: true
        }
    );
    assert_eq!(status[&key("c")], RuntimeStatus::Idle);
    assert_eq!(status[&key("d")], RuntimeStatus::Error);
    assert_eq!(status[&key("e")], RuntimeStatus::Unknown);
    let settings = home.path().join("fake.json");
    std::fs::write(&settings,json!({"live_enabled":true,"live_threads":{"a":{"type":"active","activeFlags":[]}},"live_source":{"subAgent":{"other":"guardian"}}}).to_string()).unwrap();
    assert!(client.snapshot().await.unwrap().is_empty());
    std::fs::write(
        &settings,
        json!({"live_enabled":true,"live_repeat_cursor":true}).to_string(),
    )
    .unwrap();
    assert!(client.snapshot().await.unwrap_err().contains("cursor"));
    std::fs::write(&settings, json!({"live_disconnect":true}).to_string()).unwrap();
    assert!(client.snapshot().await.is_err());
    let log = std::fs::read_to_string(home.path().join("live_requests.jsonl")).unwrap();
    assert!(!log.contains("thread/resume"));
    assert!(!log.contains("turn/start"));
}
#[test]
fn snapshots_are_source_and_generation_scoped() {
    let (_, binary, source) = setup(json!({}));
    let key = SessionKey {
        provider: ProviderId("codex".into()),
        source_id: source.id.clone(),
        native_id: "same".into(),
    };
    let session = SessionSummary {
        key: key.clone(),
        title: "A session started after discovery".into(),
        cwd: Some("/work/live".into()),
        created_at: 1,
        updated_at: 1,
        archived: false,
        can_accept_direct_input: None,
        source_kind: Some("cli".into()),
        attached_to_thread_id: None,
        subagent: None,
        git: None,
    };
    let mut browser = Browser::new(vec![SourceSpec::Codex { binary, source }]);
    browser.begin_refresh();
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 0,
        source: 0,
        statuses: BTreeMap::from([(key.clone(), RuntimeStatus::Running)]),
        folders: Default::default(),
        sessions: BTreeMap::from([(key.clone(), session.clone())]),
        error: None,
    });
    assert_eq!(browser.runtime_status(&key), RuntimeStatus::Unknown);
    assert!(browser.all().is_empty());
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 0,
        statuses: BTreeMap::from([(key.clone(), RuntimeStatus::Running)]),
        folders: Default::default(),
        sessions: BTreeMap::from([(key.clone(), session.clone())]),
        error: None,
    });
    assert_eq!(browser.runtime_status(&key), RuntimeStatus::Running);
    assert_eq!(browser.all(), vec![session.clone()]);
    assert_eq!(
        browser.folder_activity(&FolderFilter::Path("/work/live".into())),
        RuntimeStatus::Running
    );
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 0,
        statuses: BTreeMap::from([(key.clone(), RuntimeStatus::Idle)]),
        folders: Default::default(),
        sessions: BTreeMap::from([(key.clone(), session)]),
        error: None,
    });
    assert_eq!(browser.runtime_status(&key), RuntimeStatus::Idle);
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 0,
        statuses: BTreeMap::new(),
        folders: Default::default(),
        sessions: Default::default(),
        error: None,
    });
    assert_eq!(browser.runtime_status(&key), RuntimeStatus::Unloaded);
    assert!(browser.all().is_empty());
    let mut other = key.clone();
    other.source_id = tracr::domain::SourceId("other-home".into());
    assert_eq!(browser.runtime_status(&other), RuntimeStatus::Unknown);
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 0,
        statuses: BTreeMap::new(),
        folders: Default::default(),
        sessions: Default::default(),
        error: Some("offline".into()),
    });
    assert_eq!(browser.runtime_status(&key), RuntimeStatus::Unknown);
    assert_eq!(
        browser.folder_activity(&FolderFilter::Path("/".into())),
        RuntimeStatus::Unknown
    );
}

#[test]
fn standalone_status_survives_daemon_failure_and_yields_to_loaded_threads() {
    let (_, binary, source) = setup(json!({}));
    let key = SessionKey {
        provider: ProviderId("codex".into()),
        source_id: source.id.clone(),
        native_id: "one".into(),
    };
    let thread = SessionSummary {
        key: key.clone(),
        title: "Standalone thread".into(),
        cwd: Some("/work".into()),
        created_at: 1,
        updated_at: 1,
        archived: false,
        can_accept_direct_input: None,
        source_kind: Some("cli".into()),
        attached_to_thread_id: None,
        subagent: None,
        git: None,
    };
    let waiting = RuntimeStatus::Waiting {
        approval: false,
        input: true,
    };
    let mut browser = Browser::new(vec![SourceSpec::Codex { binary, source }]);
    browser.begin_refresh();
    let update_standalone = |call_id: &str, first_observed_ns| Update::StandaloneLive {
        poll_started: std::time::Instant::now(),
        generation: 1,
        source: 0,
        threads: BTreeMap::from([(key.clone(), (waiting, Some(thread.clone())))]),
        waiting: BTreeMap::from([(
            key.clone(),
            NativeWaiting {
                call_id: call_id.into(),
                first_observed_ns: Some(first_observed_ns),
            },
        )]),
    };
    browser.apply(update_standalone("ask", 10));
    assert_eq!(browser.runtime_status(&key), waiting);
    assert!(!browser.update_changes(&update_standalone("ask", 10)));
    assert!(browser.update_changes(&update_standalone("ask-again", 20)));
    browser.apply(update_standalone("ask-again", 20));
    let request = browser.standalone_waiting(&key).unwrap();
    assert_eq!(request.call_id, "ask-again");
    assert_eq!(request.first_observed_ns, Some(20));
    let update_daemon = |statuses, error| Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 0,
        statuses,
        folders: Default::default(),
        sessions: BTreeMap::new(),
        error,
    };
    browser.apply(update_daemon(
        BTreeMap::from([(key.clone(), RuntimeStatus::Running)]),
        None,
    ));
    assert_eq!(browser.runtime_status(&key), waiting);
    browser.apply(update_daemon(
        BTreeMap::from([(key.clone(), RuntimeStatus::Idle)]),
        None,
    ));
    assert_eq!(browser.runtime_status(&key), RuntimeStatus::Idle);
    browser.apply(update_daemon(BTreeMap::new(), Some("offline".into())));
    assert_eq!(browser.runtime_status(&key), waiting);
    assert_eq!(browser.folder_activity(&FolderFilter::All), waiting);
    browser.apply(Update::StandaloneLive {
        poll_started: std::time::Instant::now(),
        generation: 1,
        source: 0,
        threads: BTreeMap::new(),
        waiting: BTreeMap::new(),
    });
    assert_eq!(browser.runtime_status(&key), RuntimeStatus::Unknown);
    assert!(browser.standalone_waiting(&key).is_none());
}

#[test]
fn live_titles_override_inventory_and_survive_status_disconnect() {
    let (_, binary, source) = setup(json!({}));
    let key = SessionKey {
        provider: ProviderId("codex".into()),
        source_id: source.id.clone(),
        native_id: "inventory-thread".into(),
    };
    let mut browser = Browser::new(vec![SourceSpec::Codex { binary, source }]);
    browser.begin_refresh();
    let session = SessionSummary {
        key: key.clone(),
        title: "Stale inventory title".into(),
        cwd: Some("/work/live".into()),
        created_at: 1,
        updated_at: 1,
        archived: false,
        can_accept_direct_input: None,
        source_kind: Some("cli".into()),
        attached_to_thread_id: None,
        subagent: None,
        git: None,
    };
    browser.apply(Update::Page {
        generation: browser.generation,
        source: 0,
        sessions: vec![session],
        warnings: vec![],
    });
    let live = |title: &str, status, error| Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        generation: 1,
        source: 0,
        titles: BTreeMap::from([(key.clone(), title.into())]),
        statuses: BTreeMap::from([(key.clone(), status)]),
        folders: Default::default(),
        sessions: BTreeMap::new(),
        error,
    };
    browser.apply(live("Live rename", RuntimeStatus::Running, None));
    assert_eq!(browser.visible()[0].title, "Live rename");
    assert_eq!(browser.runtime_status(&key), RuntimeStatus::Running);
    browser.apply(live(
        "Ignored during failure",
        RuntimeStatus::Running,
        Some("offline".into()),
    ));
    assert_eq!(browser.visible()[0].title, "Live rename");
    assert_eq!(browser.runtime_status(&key), RuntimeStatus::Unknown);
    browser.apply(live("Name after reconnect", RuntimeStatus::Idle, None));
    assert_eq!(browser.visible()[0].title, "Name after reconnect");
    assert_eq!(browser.runtime_status(&key), RuntimeStatus::Idle);
}

#[test]
fn folder_activity_rolls_up_while_status_appears_in_sessions() {
    use ratatui::{Terminal, backend::TestBackend, style::Color};
    let mut browser = Browser::new(vec![SourceSpec::Fixture("fixture".into())]);
    browser.open_folder("/work/app".into());
    browser.begin_refresh();
    let session = |id: &str, path: &str, archived: bool| -> SessionSummary {
        serde_json::from_value(json!({"key":{"provider":"codex","source_id":"fixture","native_id":id},"title":"A long session title with Unicode 界界界界 and more text", "cwd":path,"created_at":1,"updated_at":2,"archived":archived,"source_kind":null,"git":null})).unwrap()
    };
    let running = session("a", "/work/app", false);
    let waiting = session("b", "/work/app/child", false);
    let archived = session("c", "/work/other", true);
    browser.apply(Update::Page {
        generation: 1,
        source: 0,
        sessions: vec![running.clone(), waiting.clone(), archived.clone()],
        warnings: vec![],
    });
    browser.apply(Update::Finished {
        generation: 1,
        source: 0,
        error: None,
    });
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 0,
        statuses: BTreeMap::from([
            (running.key.clone(), RuntimeStatus::Running),
            (
                waiting.key.clone(),
                RuntimeStatus::Waiting {
                    approval: true,
                    input: false,
                },
            ),
            (archived.key.clone(), RuntimeStatus::Running),
        ]),
        folders: Default::default(),
        sessions: Default::default(),
        error: None,
    });
    let folder = |path: &str| FolderFilter::Path(path.into());
    assert!(matches!(
        browser.folder_activity(&folder("/work/app")),
        RuntimeStatus::Waiting { .. }
    ));
    assert!(matches!(
        browser.folder_activity(&folder("/work")),
        RuntimeStatus::Waiting { .. }
    ));
    assert_eq!(
        browser.folder_activity(&folder("/work/ap")),
        RuntimeStatus::Unknown
    );
    assert_eq!(
        browser.folder_activity(&folder("/work/other")),
        RuntimeStatus::Unknown
    );
    browser.include_archived = true;
    assert_eq!(
        browser.folder_activity(&folder("/work/other")),
        RuntimeStatus::Running
    );
    let mut view = tracr::tui::View {
        drawer_open: true,
        dialog_area: true,
        focus: 0,
        ..Default::default()
    };
    let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
    terminal
        .draw(|f| tracr::tui::draw(f, &browser, &view))
        .unwrap();
    let buffer = terminal.backend().buffer();
    assert!(buffer.content.chunks(140).any(|row| {
        let text: String = row.iter().map(|cell| cell.symbol()).collect();
        text.trim_end_matches([' ', '┃', '│']).ends_with(" app")
    }));
    assert!(
        buffer
            .content
            .iter()
            .any(|c| c.symbol() == "R" && c.fg == Color::Rgb(86, 206, 128))
    );
    browser.open_folder("/work/app/child".into());
    view.workspace_sessions = true;
    view.focus = 1;
    let mut terminal = Terminal::new(TestBackend::new(36, 15)).unwrap();
    terminal
        .draw(|f| tracr::tui::draw(f, &browser, &view))
        .unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("Approval"), "{text}");
    assert!(
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .any(|cell| cell.symbol() == "A" && cell.fg == Color::Rgb(255, 165, 0))
    );
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 0,
        statuses: BTreeMap::new(),
        folders: Default::default(),
        sessions: Default::default(),
        error: None,
    });
    assert_eq!(
        browser.folder_activity(&folder("/work")),
        RuntimeStatus::Unknown
    );
}

#[test]
fn folder_status_counts_roll_up_and_follow_live_updates() {
    use RuntimeStatus::*;
    use ratatui::{Terminal, backend::TestBackend, style::Color};

    let waiting = |approval, input| Waiting { approval, input };
    let mut browser = Browser::new(vec![SourceSpec::Fixture("fixture".into())]);
    browser.open_folder("/work/app".into());
    browser.expanded.remove(Path::new("/work/app"));
    browser.begin_refresh();
    let mut sessions = Vec::new();
    let mut statuses = BTreeMap::new();
    for (index, (cwd, status, archived)) in [
        (Some("/work/app"), Some(Running), false),
        (Some("/work/app/child/leaf"), Some(Idle), false),
        (
            Some("/work/app/child/leaf"),
            Some(waiting(true, false)),
            false,
        ),
        (
            Some("/work/app/child/leaf"),
            Some(waiting(false, true)),
            false,
        ),
        (
            Some("/work/app/child/leaf"),
            Some(waiting(true, true)),
            false,
        ),
        (Some("/work/app/child/leaf"), Some(Unloaded), false),
        (Some("/work/app/child/leaf"), None, false),
        (Some("/work/app/child/leaf"), Some(Error), false),
        (Some("/work/app/child/leaf"), Some(Running), true),
        (Some("/missing"), Some(Error), false),
        (None, Some(Idle), false),
        (Some("/work/quiet"), Some(waiting(false, true)), true),
    ]
    .into_iter()
    .enumerate()
    {
        let session: SessionSummary = serde_json::from_value(json!({
            "key": {"provider":"codex","source_id":"fixture","native_id":index.to_string()},
            "title":"Session", "cwd":cwd,"created_at":1,"updated_at":2,
            "archived":archived,"source_kind":null,"git":null
        }))
        .unwrap();
        if let Some(status) = status {
            statuses.insert(session.key.clone(), status);
        }
        sessions.push(session);
    }
    let running_key = sessions[0].key.clone();
    browser.apply(Update::Page {
        generation: 1,
        source: 0,
        sessions,
        warnings: vec![],
    });
    browser.apply(Update::Finished {
        generation: 1,
        source: 0,
        error: None,
    });
    browser.apply(Update::Folder {
        generation: 1,
        path: "/missing".into(),
        status: FolderStatus::Unlinked,
    });
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 0,
        statuses: statuses.clone(),
        folders: Default::default(),
        sessions: Default::default(),
        error: None,
    });

    let app = FolderFilter::Path("/work/app".into());
    let counts = |browser: &Browser, filter| {
        let row = browser
            .folder_rows()
            .into_iter()
            .find(|row| row.filter == filter)
            .unwrap();
        (row.count, row.status_counts)
    };
    let expected = FolderStatusCounts {
        reviewing: 0,
        finished: 0,
        running: 1,
        idle: 1,
        waiting: 3,
        unloaded: 1,
        unknown: 1,
        error: 1,
    };
    assert_eq!(counts(&browser, app.clone()), (8, expected.clone()));
    assert_eq!(
        counts(&browser, FolderFilter::Path("/work".into())),
        (8, expected.clone())
    );
    assert!(
        browser
            .folder_rows()
            .iter()
            .all(|row| row.filter != FolderFilter::Path("/work/app/child".into()))
    );
    assert_eq!(
        counts(&browser, FolderFilter::Unlinked),
        (
            1,
            FolderStatusCounts {
                error: 1,
                ..Default::default()
            }
        )
    );
    assert_eq!(
        counts(&browser, FolderFilter::Unknown),
        (
            1,
            FolderStatusCounts {
                idle: 1,
                ..Default::default()
            }
        )
    );

    let view = tracr::tui::View {
        drawer_open: true,
        dialog_area: true,
        focus: 0,
        ..Default::default()
    };
    let render_buffer = |browser: &Browser, width, height| {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| tracr::tui::draw(frame, browser, &view))
            .unwrap();
        terminal.backend().buffer().clone()
    };
    let render = |browser: &Browser, width, height| {
        render_buffer(browser, width, height)
            .content
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
    };
    let has_color = |browser: &Browser, label: &str, color| {
        render_buffer(browser, 100, 54)
            .content
            .chunks_exact(100)
            .any(|row| {
                row.windows(label.len()).any(|cells| {
                    cells
                        .iter()
                        .zip(label.bytes())
                        .all(|(cell, byte)| cell.symbol().as_bytes() == [byte] && cell.fg == color)
                })
            })
    };
    let orange = Color::Rgb(255, 165, 0);
    let pale_yellow = Color::Rgb(255, 255, 170);
    let has_folder_label =
        |row: &str, label: &str| row.trim_end_matches([' ', '┃', '│', '🮇']).ends_with(label);
    let rows = render(&browser, 100, 54);
    assert!(
        rows.iter()
            .position(|row| row.contains("Unlinked folders"))
            .unwrap()
            < rows
                .iter()
                .position(|row| row.contains("Unknown folders"))
                .unwrap()
    );
    assert!(rows.iter().any(|row| has_folder_label(row, " app")));
    assert!(rows.iter().any(|row| has_folder_label(row, " work")));
    assert!(has_color(&browser, "app", orange));
    assert!(has_color(&browser, "work", orange));
    assert!(has_color(&browser, "Unlinked folders", Color::Red));
    assert!(!has_color(&browser, "quiet", orange));
    assert!(!rows.iter().any(|row| row.contains(" child ")));
    assert!(
        rows.iter()
            .any(|row| has_folder_label(row, "Unlinked folders"))
    );
    assert!(
        rows.iter()
            .any(|row| has_folder_label(row, "Unknown folders"))
    );

    browser.expanded.insert("/work/app".into());
    let rows = render(&browser, 100, 54);
    assert!(rows.iter().any(|row| has_folder_label(row, " child")));
    assert!(!rows.iter().any(|row| row.contains(" leaf ")));
    browser.folder = FolderFilter::Path("/work/app/child".into());
    let rows = render(&browser, 100, 54);
    assert!(rows.iter().any(|row| has_folder_label(row, " child")));
    assert!(rows.iter().any(|row| has_folder_label(row, " app")));
    browser.folder = app.clone();
    browser.expanded.insert("/work/app/child".into());
    let rows = render(&browser, 100, 54);
    assert!(rows.iter().any(|row| has_folder_label(row, " leaf")));

    let narrow = render(&browser, 38, 18);
    assert!(narrow.iter().any(|row| has_folder_label(row, " app")));
    let page_size = view.folder_page_size.get();
    browser.folder = FolderFilter::Unknown;
    let narrow = render(&browser, 38, 18);
    assert!(
        narrow
            .iter()
            .any(|row| has_folder_label(row, "Unknown folders"))
    );
    assert!(page_size > 0);
    assert_eq!(view.folder_page_size.get(), page_size);
    browser.folder = app.clone();

    statuses.insert(running_key, Idle);
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 0,
        statuses: statuses.clone(),
        folders: Default::default(),
        sessions: Default::default(),
        error: None,
    });
    let updated = FolderStatusCounts {
        running: 0,
        idle: 2,
        ..expected
    };
    assert_eq!(counts(&browser, app.clone()), (8, updated.clone()));
    let rows = render(&browser, 100, 54);
    assert!(rows.iter().any(|row| has_folder_label(row, " app")));
    browser.include_archived = true;
    assert_eq!(
        counts(&browser, app),
        (
            9,
            FolderStatusCounts {
                running: 1,
                ..updated
            }
        )
    );
    let rows = render(&browser, 100, 54);
    assert!(rows.iter().any(|row| has_folder_label(row, " quiet")));
    assert!(rows.iter().any(|row| has_folder_label(row, " app")));
    assert!(has_color(&browser, "quiet", orange));
    for status in statuses.values_mut() {
        if matches!(status, Waiting { .. } | Error) {
            *status = Idle;
        }
    }
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 0,
        statuses,
        folders: Default::default(),
        sessions: Default::default(),
        error: None,
    });
    let rows = render(&browser, 100, 54);
    assert!(rows.iter().any(|row| has_folder_label(row, " app")));
    assert!(rows.iter().any(|row| has_folder_label(row, " quiet")));
    assert!(has_color(&browser, "app", Color::Rgb(86, 206, 128)));
    browser.include_archived = false;
    assert!(has_color(&browser, "app", pale_yellow));
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        folders: Default::default(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 0,
        statuses: BTreeMap::new(),
        sessions: Default::default(),
        error: None,
    });
    assert!(has_color(&browser, "app", Color::Reset));
}

#[test]
fn identical_native_ids_in_different_homes_keep_independent_status() {
    let mut browser = Browser::new(vec![
        SourceSpec::Fixture("one".into()),
        SourceSpec::Fixture("two".into()),
    ]);
    browser.begin_refresh();
    let key = |source: &str| SessionKey {
        provider: ProviderId("codex".into()),
        source_id: tracr::domain::SourceId(source.into()),
        native_id: "same".into(),
    };
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 0,
        statuses: BTreeMap::from([(key("one"), RuntimeStatus::Running)]),
        folders: Default::default(),
        sessions: Default::default(),
        error: None,
    });
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 1,
        statuses: BTreeMap::from([(
            key("two"),
            RuntimeStatus::Waiting {
                approval: false,
                input: true,
            },
        )]),
        folders: Default::default(),
        sessions: Default::default(),
        error: None,
    });
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: BTreeMap::new(),
        generation: 1,
        source: 0,
        statuses: BTreeMap::new(),
        folders: Default::default(),
        sessions: Default::default(),
        error: Some("disconnected".into()),
    });
    assert_eq!(browser.runtime_status(&key("one")), RuntimeStatus::Unknown);
    assert_eq!(
        browser.runtime_status(&key("two")),
        RuntimeStatus::Waiting {
            approval: false,
            input: true
        }
    );
    browser.begin_refresh();
    assert_eq!(browser.runtime_status(&key("two")), RuntimeStatus::Unknown);
}
