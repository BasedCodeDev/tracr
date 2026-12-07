use std::path::{Path, PathBuf};
use tracr::{
    browser::{Browser, FolderFilter, SourceSpec, Update},
    config::{SourceConfig, source_id},
    domain::*,
    providers::{SessionProvider, codex::CodexProvider, fixture::FixtureProvider},
};

fn workspace_view(tab: usize) -> tracr::tui::View {
    tracr::tui::View {
        drawer_open: true,
        dialog_area: true,
        workspace_sessions: tab == 1,
        focus: tab,
        ..Default::default()
    }
}

fn screen_lines(terminal: &ratatui::Terminal<ratatui::backend::TestBackend>) -> Vec<String> {
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect()
        })
        .collect()
}

fn catalog() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sessions/catalog.json")
}
async fn loaded() -> Browser {
    let provider = FixtureProvider::open(&catalog()).unwrap();
    let inventory = tracr::app::collect(&provider).await;
    let mut browser = Browser::new(vec![SourceSpec::Fixture(catalog())]);
    browser.begin_refresh();
    browser.apply(Update::Page {
        generation: browser.generation,
        source: 0,
        sessions: inventory.sessions,
        warnings: vec![],
    });
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: None,
    });
    browser
}

#[tokio::test]
async fn search_is_global_and_archive_aware_and_clear_restores_folder() {
    let mut browser = loaded().await;
    browser.folder = FolderFilter::Path(PathBuf::from("/unrelated"));
    assert!(browser.visible().is_empty());
    browser.query = "CAFÉ codex".into();
    assert_eq!(browser.visible().len(), 1);
    browser.query = "archived".into();
    assert!(browser.visible().is_empty());
    browser.include_archived = true;
    assert_eq!(browser.visible().len(), 1);
    browser.query.clear();
    assert!(browser.visible().is_empty());
    assert_eq!(
        browser.folder,
        FolderFilter::Path(PathBuf::from("/unrelated"))
    );
}
#[tokio::test]
async fn refresh_preserves_selection_and_ignores_old_generations() {
    let mut browser = loaded().await;
    let original = browser.all();
    let key = original[0].key.clone();
    browser.selected = Some(key.clone());
    let old = browser.generation;
    browser.begin_refresh();
    browser.apply(Update::Finished {
        generation: old,
        source: 0,
        error: None,
    });
    assert!(browser.loading());
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: Some("disconnected".into()),
    });
    assert_eq!(browser.all(), original);
    assert_eq!(browser.selected, Some(key));
    assert!(!browser.diagnostics()[0].complete);
    browser.begin_refresh();
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: None,
    });
    assert!(browser.all().is_empty());
    assert!(browser.selected.is_none());
}
#[tokio::test]
async fn folder_matching_is_exact_and_unlinked_excludes_permission_errors() {
    let mut browser = loaded().await;
    let mut records = browser.all();
    records.truncate(2);
    records[0].cwd = Some("/work/app/src".into());
    records[1].cwd = Some("/work/apple".into());
    browser.begin_refresh();
    browser.apply(Update::Page {
        generation: browser.generation,
        source: 0,
        sessions: records.clone(),
        warnings: vec![],
    });
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: None,
    });
    browser.folder = FolderFilter::Path("/work/app".into());
    assert!(browser.visible().is_empty());
    browser.open_folder("/work/app/src".into());
    assert_eq!(browser.visible().len(), 1);
    browser
        .folders
        .insert("/work/app/src".into(), FolderStatus::Unlinked);
    browser.folders.insert(
        "/work/apple".into(),
        FolderStatus::Inaccessible {
            reason: "permission denied".into(),
        },
    );
    browser.folder = FolderFilter::Unlinked;
    assert_eq!(browser.visible().len(), 1);
}
#[tokio::test]
async fn layouts_render_normal_narrow_and_tiny_and_search_keys_are_text() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend};
    let mut browser = loaded().await;
    let view = workspace_view(0);
    for (width, height) in [(140, 40), (60, 20), (8, 2), (1, 1)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| tracr::tui::draw(f, &browser, &view))
            .unwrap();
        if width > 12 {
            assert!(
                screen_lines(&terminal)
                    .iter()
                    .any(|row| row.contains("╭Projects"))
            );
        }
    }
    let mut view = workspace_view(1);
    view.editing = true;
    view.search_control = 4;
    tracr::tui::handle_key(
        &mut browser,
        &mut view,
        KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
    );
    assert_eq!(
        tracr::tui::handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)
        ),
        tracr::tui::Action::Continue
    );
    assert_eq!(view.search_query, "q");
    assert!(browser.query.is_empty());
    tracr::tui::handle_key(
        &mut browser,
        &mut view,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    );
    assert!(view.drawer_open && view.editing);
    assert_eq!(view.search_query, "q");
    assert!(browser.query.is_empty());
    assert!(tracr::browser::safe_text("\x1b[31m").starts_with("\\u{1b}"));
}

fn fake(settings: serde_json::Value) -> (tempfile::TempDir, PathBuf, SourceConfig) {
    let temp = tempfile::tempdir().unwrap();
    // Shared immutable executable avoids ETXTBSY when parallel tests fork while
    // another test is copying a new executable. Settings stay in each unique home.
    let binary = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/app-server/fake.py");
    std::fs::write(temp.path().join("fake.json"), settings.to_string()).unwrap();
    let source = SourceConfig {
        id: source_id(&ProviderId("codex".into()), temp.path()),
        home: temp.path().to_owned(),
    };
    (temp, binary, source)
}
#[tokio::test]
async fn codex_pages_archive_partitions_and_reads_metadata_without_resuming() {
    let (temp, binary, source) = fake(serde_json::json!({}));
    let provider = CodexProvider::connect(&binary, source).await.unwrap();
    let result = tracr::app::collect(&provider).await;
    assert!(result.complete);
    assert_eq!(result.sessions.len(), 3);
    assert_eq!(result.sessions.iter().filter(|s| s.archived).count(), 1);
    let original = &result.sessions[0];
    let read = provider.read(&original.key).await.unwrap().unwrap();
    assert_ne!(read.cwd, original.cwd);
    provider.close().await;
    let requests = std::fs::read_to_string(temp.path().join("requests.jsonl")).unwrap();
    assert!(!requests.contains("thread/resume"));
    assert!(!requests.contains("turn/start"));
}
#[tokio::test]
async fn malformed_records_preserve_valid_sessions_and_mark_incomplete() {
    let (_temp, binary, source) = fake(serde_json::json!({"malformed":true}));
    let provider = CodexProvider::connect(&binary, source).await.unwrap();
    let result = tracr::app::collect(&provider).await;
    assert!(!result.complete);
    assert_eq!(result.sessions.len(), 3);
    assert!(result.error.is_some());
    provider.close().await;
}
#[tokio::test]
async fn process_exit_and_bad_executable_are_provider_errors() {
    let (_temp, binary, source) = fake(serde_json::json!({"exit":true}));
    assert!(
        CodexProvider::connect(Path::new("/no-such-codex"), source.clone())
            .await
            .is_err()
    );
    let provider = CodexProvider::connect(&binary, source).await.unwrap();
    assert!(provider.list(None).await.is_err());
    provider.close().await;
}
#[tokio::test]
async fn multi_source_discovery_preserves_other_homes_when_one_fails() {
    let (_one, bin1, source1) = fake(serde_json::json!({}));
    let (_two, bin2, source2) = fake(serde_json::json!({}));
    let specs = vec![
        SourceSpec::Codex {
            binary: bin1,
            source: source1.clone(),
        },
        SourceSpec::Codex {
            binary: bin2,
            source: source2,
        },
        SourceSpec::Codex {
            binary: "/missing".into(),
            source: source1,
        },
    ];
    let mut browser = Browser::new(specs);
    let mut discovery = tracr::browser::Discovery::new();
    discovery.refresh(&mut browser);
    while browser.loading() {
        browser.apply(discovery.rx.recv().await.unwrap());
    }
    assert_eq!(browser.all().len(), 6);
    assert!(!browser.diagnostics()[2].complete);
    discovery.close(&mut browser).await;
}
#[test]
fn tui_rejects_non_terminal_before_launching_provider() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_tracr"))
        .args(["--fixture"])
        .arg(catalog())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("requires a terminal"));
}

#[tokio::test]
async fn stalled_rpc_times_out_and_closes_owned_process() {
    let (_temp, binary, source) = fake(serde_json::json!({"timeout":true}));
    let provider = CodexProvider::connect(&binary, source).await.unwrap();
    let error = tokio::time::timeout(std::time::Duration::from_secs(25), provider.list(None))
        .await
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("timed out"));
    provider.close().await;
}

#[test]
fn terminal_attributes_restore_after_quit_interrupt_and_termination() {
    let result = std::process::Command::new("python3")
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/app-server/terminal_check.py"),
        )
        .arg(env!("CARGO_BIN_EXE_tracr"))
        .arg(catalog())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[tokio::test]
async fn directory_mismatch_is_visible_without_regrouping() {
    let mut browser = loaded().await;
    let session = browser.visible()[0].clone();
    browser.selected = Some(session.key.clone());
    let mut detail = session.clone();
    detail.cwd = Some("/new-folder".into());
    browser.apply(Update::Detail {
        generation: browser.generation,
        key: session.key.clone(),
        value: Box::new(Ok(Some(detail))),
    });
    assert_eq!(
        browser
            .all()
            .into_iter()
            .find(|s| s.key == session.key)
            .unwrap()
            .cwd,
        session.cwd
    );
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(150, 45)).unwrap();
    let view = tracr::tui::View {
        focus: 1,
        info: Some(tracr::tui::InfoModal::new(&browser, session.clone())),
        ..Default::default()
    };
    terminal
        .draw(|frame| tracr::tui::draw(frame, &browser, &view))
        .unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("Folder differs from Codex"));
}

#[tokio::test]
async fn resume_preparation_uses_fresh_directory_and_rejects_unsafe_targets() {
    let (temp, binary, source) = fake(serde_json::json!({}));
    let provider = CodexProvider::connect(&binary, source.clone())
        .await
        .unwrap();
    let inventory = tracr::app::collect(&provider).await;
    let session = inventory.sessions.iter().find(|s| !s.archived).unwrap();
    assert!(provider.prepare_resume(session).await.is_err());
    let cwd = temp.path().join("resume");
    std::fs::create_dir(&cwd).unwrap();
    let command = provider.prepare_resume(session).await.unwrap();
    assert_eq!(command.cwd, cwd);
    assert_eq!(command.executable, binary);
    assert_eq!(
        command.args,
        vec![
            std::ffi::OsString::from("resume"),
            "--cd".into(),
            cwd.into_os_string(),
            "-c".into(),
            r#"tui.terminal_title=["session-id"]"#.into(),
            "--".into(),
            session.key.native_id.clone().into()
        ]
    );
    assert_eq!(
        command.env,
        vec![("CODEX_HOME".into(), source.home.into_os_string())]
    );
    let mut blocked = session.clone();
    blocked.archived = true;
    assert!(provider.prepare_resume(&blocked).await.is_err());
    blocked.archived = false;
    blocked.can_accept_direct_input = Some(false);
    assert!(provider.prepare_resume(&blocked).await.is_err());
    blocked.can_accept_direct_input = None;
    blocked.key.source_id.0.push_str("wrong");
    assert!(provider.prepare_resume(&blocked).await.is_err());
    provider.close().await;
}

#[tokio::test]
async fn enter_respects_focus_search_and_pending_preparation() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tracr::tui::{Action, View, handle_key};
    let mut browser = loaded().await;
    let mut view = View {
        drawer_open: true,
        dialog_area: true,
        focus: 0,
        ..View::default()
    };
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(handle_key(&mut browser, &mut view, enter), Action::Continue);
    let target = browser.search_results("Build tracr").pop().unwrap();
    browser.open_folder(target.cwd.unwrap());
    let mut view = workspace_view(1);
    view.search_selected = Some(target.key);
    view.search_control = 4;
    assert_eq!(
        handle_key(&mut browser, &mut view, enter),
        Action::ResumeSelected
    );
    view.editing = true;
    assert_eq!(
        handle_key(&mut browser, &mut view, enter),
        Action::ResumeSelected
    );
    assert!(view.editing);
    view.preparing = true;
    assert_eq!(handle_key(&mut browser, &mut view, enter), Action::Continue);
    let provider = FixtureProvider::open(&catalog()).unwrap();
    assert!(provider.prepare_resume(&browser.all()[0]).await.is_err());
}

#[tokio::test]
async fn initial_folder_shows_direct_sessions_and_survives_empty_refresh() {
    let mut browser = loaded().await;
    let mut sessions = browser.all();
    sessions.truncate(4);
    for (session, path) in
        sessions
            .iter_mut()
            .zip(["/work/app", "/work/app/src", "/work/app-other", "/work/app"])
    {
        session.cwd = Some(path.into());
        session.archived = false;
    }
    sessions[3].archived = true;
    browser.open_folder("/work/app".into());
    browser.begin_refresh();
    browser.apply(Update::Page {
        generation: browser.generation,
        source: 0,
        sessions,
        warnings: vec![],
    });
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: None,
    });
    assert_eq!(browser.visible().len(), 1);
    assert!(
        browser
            .folder_rows()
            .iter()
            .any(|row| row.filter == browser.folder)
    );
    assert!(browser.expanded.contains(std::path::Path::new("/work")));
    assert_eq!(
        browser.visible()[0].cwd.as_deref(),
        Some(std::path::Path::new("/work/app"))
    );
    assert_eq!(
        browser
            .folder_rows()
            .iter()
            .find(|row| row.filter == browser.folder)
            .unwrap()
            .count,
        2
    );
    browser.include_archived = true;
    assert_eq!(browser.visible().len(), 2);
    assert!(
        browser
            .visible()
            .iter()
            .all(|s| s.cwd.as_deref() == Some(std::path::Path::new("/work/app")))
    );
    assert_eq!(
        browser
            .folder_rows()
            .iter()
            .find(|row| row.filter == browser.folder)
            .unwrap()
            .count,
        3
    );
    browser.include_archived = false;
    browser.open_folder("/work/app/src".into());
    assert_eq!(browser.visible().len(), 1);
    assert_eq!(
        browser.visible()[0].cwd.as_deref(),
        Some(std::path::Path::new("/work/app/src"))
    );
    browser.open_folder("/work".into());
    assert!(browser.visible().is_empty());
    assert_eq!(
        browser
            .folder_rows()
            .iter()
            .find(|row| row.filter == browser.folder)
            .unwrap()
            .count,
        3
    );
    browser.open_folder("/work/app".into());
    browser.query = "app/src".into();
    assert_eq!(browser.visible().len(), 1);
    assert_eq!(
        browser.visible()[0].cwd.as_deref(),
        Some(std::path::Path::new("/work/app/src"))
    );
    browser.query = "app-other".into();
    assert_eq!(browser.visible().len(), 1);
    browser.query.clear();
    assert_eq!(browser.visible().len(), 1);
    browser.begin_refresh();
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: None,
    });
    assert!(browser.visible().is_empty());
    assert!(
        browser
            .folder_rows()
            .iter()
            .any(|row| row.filter == browser.folder && row.count == 0)
    );
}

#[tokio::test]
async fn folder_focus_cycles_within_workspace_until_escape() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tracr::tui::{View, handle_key};
    let mut browser = loaded().await;
    let mut view = View::default();
    view.terminals.borrow_mut().active = Some(1);
    handle_key(
        &mut browser,
        &mut view,
        KeyEvent::new(KeyCode::Char('`'), KeyModifiers::ALT),
    );
    handle_key(
        &mut browser,
        &mut view,
        KeyEvent::new(KeyCode::Char('1'), KeyModifiers::ALT),
    );
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    handle_key(&mut browser, &mut view, key(KeyCode::End));
    let last = browser.folder.clone();
    assert!(matches!(last, FolderFilter::Path(_)));
    handle_key(&mut browser, &mut view, key(KeyCode::Down));
    assert_eq!(browser.folder, last);
    handle_key(&mut browser, &mut view, key(KeyCode::Up));
    assert!(matches!(browser.folder, FolderFilter::Path(_)));
    assert_ne!(browser.folder, last);
    handle_key(&mut browser, &mut view, key(KeyCode::Down));
    assert_eq!(browser.folder, last);
    for code in [KeyCode::Tab, KeyCode::BackTab] {
        handle_key(&mut browser, &mut view, key(code));
        assert_eq!(view.focus, 0);
        assert_eq!(browser.folder, last);
    }
    handle_key(
        &mut browser,
        &mut view,
        KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT),
    );
    assert!(view.drawer_open && !view.workspace_sessions);
    assert_eq!(view.message.as_deref(), Some("Open a workspace first."));
    assert_eq!(browser.folder, last);
    handle_key(&mut browser, &mut view, key(KeyCode::Esc));
    assert!(!view.drawer_open);
    assert_eq!(view.focus, 1);
}

#[tokio::test]
async fn guardian_metadata_is_hidden_without_dropping_other_sessions_or_pages() {
    let (temp, binary, source) = fake(serde_json::json!({"guardians":true}));
    let provider = CodexProvider::connect(&binary, source).await.unwrap();
    let result = tracr::app::collect(&provider).await;
    assert!(result.complete);
    assert_eq!(result.sessions.len(), 4);
    assert_eq!(result.sessions.iter().filter(|s| s.archived).count(), 2);
    assert!(result.sessions.iter().any(|s| s.title == "Guardian review"));
    assert!(
        result
            .sessions
            .iter()
            .any(|s| s.key.native_id == "other-second")
    );
    assert!(
        result
            .sessions
            .iter()
            .all(|s| !s.key.native_id.starts_with("guardian-")
                && !s.key.native_id.starts_with("legacy-"))
    );
    std::fs::write(temp.path().join("fake.json"), r#"{"guardian_read":true}"#).unwrap();
    let session = &result.sessions[0];
    assert!(provider.read(&session.key).await.unwrap().is_none());
    assert!(provider.prepare_resume(session).await.is_err());
    provider.close().await;
}

#[test]
fn escape_closes_drawer_and_closes_help_and_cancels_resume() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tracr::tui::{Action, View, handle_key};
    let mut browser = Browser::new(vec![]);
    browser.query = "keep filter".into();
    let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let mut workspace = View {
        focus: 0,
        drawer_open: true,
        dialog_area: true,
        ..View::default()
    };
    workspace.terminals.get_mut().active = Some(7);
    assert_eq!(
        handle_key(&mut browser, &mut workspace, escape),
        Action::Continue
    );
    assert!(!workspace.drawer_open);
    assert_eq!(workspace.focus, 1);
    assert_eq!(browser.query, "keep filter");
    let mut view = View {
        focus: 1,
        help: true,
        ..View::default()
    };
    assert_eq!(
        handle_key(&mut browser, &mut view, escape),
        Action::Continue
    );
    assert!(!view.help);
    assert_eq!(view.focus, 1);
    view.preparing = true;
    assert_eq!(
        handle_key(&mut browser, &mut view, escape),
        Action::CancelResume
    );
    assert_eq!(view.focus, 1);
}

#[tokio::test]
async fn sessions_search_resumes_a_selected_workspace_result() {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use tracr::tui::{Action, draw, handle_key};
    let mut browser = loaded().await;
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let elsewhere = temp.path().join("elsewhere");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&elsewhere).unwrap();

    let mut rows = browser.all();
    for session in &mut rows {
        session.cwd = Some(match session.title.as_str() {
            "Build tracr" | "API work" => workspace.clone(),
            _ => elsewhere.clone(),
        });
    }
    browser.begin_refresh();
    browser.apply(Update::Page {
        generation: browser.generation,
        source: 0,
        sessions: rows,
        warnings: vec![],
    });
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: None,
    });
    browser.open_folder(workspace);
    let original_folder = browser.folder.clone();
    let original_selection = browser.selected.clone();
    let target = browser.search_results("Build tracr").pop().unwrap();
    let other = browser.search_results("API work").pop().unwrap();

    let mut view = workspace_view(1);
    view.editing = true;
    view.search_control = 4;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let enter = key(KeyCode::Enter);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
    terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
    let text = screen_lines(&terminal).join("\n");
    assert!(text.contains("│New session in "));
    assert!(text.contains("Build tracr") && text.contains("API work"));
    assert!(!text.contains("Unicode café"));

    handle_key(&mut browser, &mut view, key(KeyCode::Home));
    assert_eq!(view.search_selected.as_ref(), Some(&other.key));
    handle_key(&mut browser, &mut view, key(KeyCode::Down));
    assert_eq!(view.search_selected.as_ref(), Some(&target.key));
    handle_key(&mut browser, &mut view, key(KeyCode::Up));
    assert_eq!(view.search_selected.as_ref(), Some(&other.key));

    handle_key(&mut browser, &mut view, key(KeyCode::Char('/')));
    for c in "café".chars() {
        handle_key(&mut browser, &mut view, key(KeyCode::Char(c)));
    }
    assert_eq!(view.search_query, "café");
    assert_eq!(handle_key(&mut browser, &mut view, enter), Action::Continue);
    assert!(view.resume_selection.is_none());

    handle_key(
        &mut browser,
        &mut view,
        KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
    );
    for c in "Build tracr".chars() {
        handle_key(&mut browser, &mut view, key(KeyCode::Char(c)));
    }
    assert_eq!(
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat),
        ),
        Action::Continue
    );
    assert!(view.editing);
    assert_eq!(
        handle_key(&mut browser, &mut view, enter),
        Action::ResumeSelected
    );
    assert_eq!(view.resume_selection, Some(target.key));
    assert_eq!(browser.folder, original_folder);
    assert_eq!(browser.selected, original_selection);
    assert_eq!(view.focus, 1);

    view.search_query = "no-such-session-jkqar".into();
    for (width, height) in [(140, 40), (60, 20), (12, 4)] {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
    }
}

#[tokio::test]
async fn global_recovery_lists_missing_and_unknown_sessions_and_respects_archives() {
    use crossterm::event::KeyCode;
    use ratatui::{Terminal, backend::TestBackend};
    use tracr::tui::{draw, handle_key};

    let mut browser = loaded().await;
    let missing = browser.search_results("Missing folder").pop().unwrap();
    browser
        .folders
        .insert(missing.cwd.unwrap(), FolderStatus::Unlinked);
    browser.include_archived = true;
    let archived = browser.search_results("Archived task").pop().unwrap();
    browser
        .folders
        .insert(archived.cwd.unwrap(), FolderStatus::Unlinked);
    browser.include_archived = false;

    let mut view = workspace_view(0);
    let folder = browser.folder.clone();
    let open_recovery = |browser: &mut Browser, view: &mut tracr::tui::View| {
        handle_key(browser, view, KeyCode::Char('?').into());
        for c in "Recover unlinked or unknown sessions".chars() {
            handle_key(browser, view, KeyCode::Char(c).into());
        }
        handle_key(browser, view, KeyCode::Enter.into());
        assert!(!view.help);
        assert!(view.session_recovery.is_some());
    };

    let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
    for include_archived in [false, true] {
        browser.include_archived = include_archived;
        open_recovery(&mut browser, &mut view);
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let text = screen_lines(&terminal).join("\n");
        assert!(text.contains("Session recovery"));
        assert!(text.contains("Missing folder"));
        assert!(text.contains("No folder recorded"));
        assert_eq!(text.contains("Archived task"), include_archived);
        handle_key(&mut browser, &mut view, KeyCode::Esc.into());
        assert!(view.session_recovery.is_none());
        assert_eq!(browser.folder, folder);
        assert!(view.drawer_open && !view.workspace_sessions);
    }
}

#[test]
fn empty_folder_creation_picker_and_validation() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tracr::tui::{Action, View, handle_key};
    let temp = tempfile::tempdir().unwrap();
    let spec = |name: &str| SourceSpec::Codex {
        binary: "codex".into(),
        source: SourceConfig {
            id: source_id(&ProviderId("codex".into()), &temp.path().join(name)),
            home: temp.path().join(name),
        },
    };
    let mut browser = Browser::new(vec![spec("one")]);
    browser.open_folder(temp.path().to_owned());
    assert!(
        browser
            .folder_rows()
            .iter()
            .all(|r| r.filter != FolderFilter::All)
    );
    let mut view = View {
        focus: 1,
        ..View::default()
    };
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    assert_eq!(
        handle_key(&mut browser, &mut view, key(KeyCode::Enter)),
        Action::CreateNew(0)
    );
    let command = browser.specs[0].prepare_new(temp.path()).unwrap();
    assert_eq!(command.cwd, temp.path());
    assert_eq!(
        command.args,
        vec![
            std::ffi::OsString::from("--cd"),
            temp.path().as_os_str().to_owned(),
            "--approve-for-me".into(),
            "-c".into(),
            r#"tui.terminal_title=["session-id"]"#.into(),
        ]
    );
    assert_eq!(command.env[0].1, temp.path().join("one").as_os_str());
    assert!(
        browser.specs[0]
            .prepare_new(&temp.path().join("missing"))
            .is_err()
    );
    assert!(browser.specs[0].prepare_new(Path::new("relative")).is_err());
    let file = temp.path().join("file");
    std::fs::write(&file, "").unwrap();
    assert!(browser.specs[0].prepare_new(&file).is_err());
    browser.specs.push(spec("two"));
    assert_eq!(
        handle_key(&mut browser, &mut view, key(KeyCode::Enter)),
        Action::Continue
    );
    assert_eq!(view.source_picker, Some(0));
    handle_key(&mut browser, &mut view, key(KeyCode::Down));
    assert_eq!(
        handle_key(&mut browser, &mut view, key(KeyCode::Enter)),
        Action::CreateNew(1)
    );
    handle_key(&mut browser, &mut view, key(KeyCode::Enter));
    handle_key(&mut browser, &mut view, key(KeyCode::Esc));
    assert_eq!(view.source_picker, None);
    browser.begin_refresh();
    assert_eq!(
        handle_key(&mut browser, &mut view, key(KeyCode::Enter)),
        Action::Continue
    );
    assert!(view.source_picker.is_none());
}

#[tokio::test]
async fn action_menu_navigates_cancels_and_dispatches_without_changing_context() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tracr::tui::{Action, View, handle_key};
    let mut browser = loaded().await;
    let mut view = View {
        focus: 1,
        ..View::default()
    };
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let selected = browser.selected.clone();
    handle_key(&mut browser, &mut view, key(KeyCode::Char('?')));
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(50, 20)).unwrap();
    terminal
        .draw(|frame| tracr::tui::draw(frame, &browser, &view))
        .unwrap();
    let last = view.help_entries.as_ref().unwrap().len() - 1;
    handle_key(&mut browser, &mut view, key(KeyCode::PageDown));
    assert!(view.help_selected > 1 && view.help_selected < last);
    handle_key(&mut browser, &mut view, key(KeyCode::PageUp));
    assert_eq!(view.help_selected, 0);
    handle_key(&mut browser, &mut view, key(KeyCode::End));
    assert_eq!(view.help_selected, last);
    handle_key(&mut browser, &mut view, key(KeyCode::Home));
    handle_key(&mut browser, &mut view, key(KeyCode::Down));
    assert_eq!(view.help_selected, 1);
    view.help_selected = view
        .help_entries
        .as_ref()
        .unwrap()
        .iter()
        .position(|e| e.label == "Create new session")
        .unwrap();
    assert_eq!(
        handle_key(&mut browser, &mut view, key(KeyCode::Enter)),
        Action::Continue
    );
    assert!(view.help);
    assert_eq!(browser.selected, selected);
    assert_eq!(view.focus, 1);
    handle_key(&mut browser, &mut view, key(KeyCode::Esc));
    assert!(!view.help);
    assert_eq!(view.focus, 1);
    handle_key(&mut browser, &mut view, key(KeyCode::Char('?')));
    assert_eq!(view.help_selected, 0);
    view.help_selected = view
        .help_entries
        .as_ref()
        .unwrap()
        .iter()
        .position(|e| e.label == "Refresh sessions")
        .unwrap();
    assert_eq!(
        handle_key(&mut browser, &mut view, key(KeyCode::Enter)),
        Action::Refresh
    );
    assert!(!view.help);
    handle_key(&mut browser, &mut view, key(KeyCode::Char('?')));
    view.help_selected = view
        .help_entries
        .as_ref()
        .unwrap()
        .iter()
        .position(|e| e.label.contains("Search"))
        .unwrap();
    handle_key(&mut browser, &mut view, key(KeyCode::Enter));
    assert!(view.drawer_open && !view.workspace_sessions);
    assert_eq!(view.message.as_deref(), Some("Open a workspace first."));
    assert!(!view.help);
    assert_eq!(browser.selected, selected);
}

#[tokio::test]
async fn action_menu_scrolls_selection_into_view_and_handles_small_layouts() {
    use ratatui::{Terminal, backend::TestBackend};
    use tracr::tui::{View, draw};
    let browser = loaded().await;
    for (width, height) in [(140, 40), (60, 20), (36, 15), (12, 4)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut view = View {
            help: true,
            help_selected: usize::MAX,
            drawer_open: true,
            dialog_area: true,
            focus: 0,
            ..View::default()
        };
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        if width >= 36 {
            let text: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains("archived sessions"), "{width}x{height}");
            assert!(text.contains("Esc close"));
            view.help_selected = 0;
            terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains("Open workspace"));
        }
    }
}

#[tokio::test]
async fn native_current_directory_wins_and_unindexed_sessions_are_reconciled() {
    for settings in [
        serde_json::json!({"db_cwd":"/native/current"}),
        serde_json::json!({"db_empty":true,"read_cwd":"/native/current"}),
        serde_json::json!({"db_unavailable":true,"read_cwd":"/native/current"}),
    ] {
        let unavailable = settings.get("db_unavailable").is_some();
        let (_temp, binary, source) = fake(settings);
        let provider = CodexProvider::connect(&binary, source).await.unwrap();
        let inventory = tracr::app::collect(&provider).await;
        assert_eq!(inventory.complete, !unavailable);
        assert_eq!(inventory.sessions.len(), 3);
        assert!(
            inventory
                .sessions
                .iter()
                .all(|s| s.cwd.as_deref() == Some(Path::new("/native/current")))
        );
        assert_eq!(inventory.sessions.iter().filter(|s| s.archived).count(), 1);
        provider.close().await;
    }
}

#[tokio::test]
async fn unlinked_rows_use_explicit_undimmed_labels_and_footer_preserves_primary_controls() {
    use ratatui::{
        Terminal,
        backend::TestBackend,
        style::{Color, Modifier},
    };
    use tracr::tui::{View, draw};
    let mut browser = loaded().await;
    let session = browser
        .visible()
        .into_iter()
        .find(|s| s.cwd.is_some())
        .unwrap();
    let path = session.cwd.clone().unwrap();
    browser.open_folder(path.clone());
    browser.sources[0]
        .live
        .insert(session.key.clone(), RuntimeStatus::Running);
    for status in [
        None,
        Some(FolderStatus::Available),
        Some(FolderStatus::Unknown),
        Some(FolderStatus::Inaccessible {
            reason: "Permission denied".into(),
        }),
        Some(FolderStatus::Unlinked),
    ] {
        browser.folders.clear();
        if let Some(status) = status.clone() {
            browser.folders.insert(path.clone(), status);
        }
        let unlinked = status == Some(FolderStatus::Unlinked);
        for selected in [false, true] {
            browser.selected = selected.then(|| session.key.clone());
            for width in [36, 80, 140] {
                let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
                let view = View {
                    message: Some("Test message".into()),
                    ..workspace_view(1)
                };
                terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
                let buffer = terminal.backend().buffer();
                let line = |row: u16| {
                    (0..width)
                        .map(|col| buffer[(col, row)].symbol())
                        .collect::<String>()
                };
                assert!((0..24).any(|y| line(y).contains('?')));
                assert!((0..24).any(|y| line(y).contains("Test message")));
                let mut labels = 0;
                for row in 1..21 {
                    for col in 0..width.saturating_sub(7) {
                        let word = (col..col + 8)
                            .map(|x| buffer[(x, row)].symbol())
                            .collect::<String>();
                        if word == "Unlinked" && buffer[(col, row)].fg == Color::Rgb(255, 165, 0) {
                            labels += 1;
                            assert!(!buffer[(col, row)].modifier.contains(Modifier::DIM));
                        }
                    }
                }
                assert_eq!(
                    labels > 0,
                    unlinked,
                    "width={width}, selected={selected}, status={status:?}"
                );
                if width >= 80 {
                    let text = (0..21).map(line).collect::<Vec<_>>().join("\n");
                    assert!(text.contains("Running"));
                }
            }
        }
    }
}

#[tokio::test]
async fn information_modal_is_requested_pinned_scrollable_and_blocks_browser_actions() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tracr::tui::{Action, View, draw, handle_key};
    let mut browser = loaded().await;
    let session = browser.visible()[0].clone();
    browser.selected = Some(session.key.clone());
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut view = View {
        drawer_open: true,
        dialog_area: true,
        focus: 0,
        ..View::default()
    };
    handle_key(&mut browser, &mut view, key(KeyCode::Char('i')));
    assert!(view.info.is_none());
    let session = browser.search_results("Build tracr").pop().unwrap();
    browser.open_folder(session.cwd.clone().unwrap());
    let mut view = workspace_view(1);
    view.editing = true;
    view.search_control = 4;
    view.search_selected = Some(session.key.clone());
    handle_key(&mut browser, &mut view, key(KeyCode::Char('i')));
    assert!(view.info.is_some());
    let folder = browser.folder.clone();
    let selected = browser.selected.clone();
    for (width, height) in [(140, 40), (60, 20), (24, 10), (12, 4), (8, 3)] {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| draw(f, &browser, &view)).unwrap();
        handle_key(&mut browser, &mut view, key(KeyCode::End));
        let info = view.info.as_ref().unwrap();
        assert_eq!(info.dialog.scroll, info.dialog.scroll_limit.get());
        handle_key(&mut browser, &mut view, key(KeyCode::Home));
        assert_eq!(view.info.as_ref().unwrap().dialog.scroll, 0);
    }
    for code in [
        KeyCode::Right,
        KeyCode::Tab,
        KeyCode::Down,
        KeyCode::Char('l'),
        KeyCode::Char('/'),
    ] {
        assert_eq!(
            handle_key(&mut browser, &mut view, key(code)),
            Action::Continue
        );
    }
    assert_eq!(browser.folder, folder);
    assert_eq!(browser.selected, selected);
    assert_eq!(view.focus, 1);
    assert_eq!(
        handle_key(&mut browser, &mut view, key(KeyCode::Char('c'))),
        Action::CopyInformation
    );
    browser.selected = None;
    view.search_query = "no matching row".into();
    browser
        .details
        .insert(session.key.clone(), Err("Metadata unavailable".into()));
    let info = view.info.as_mut().unwrap();
    info.refresh(&browser);
    assert!(info.dialog.report().contains("Metadata unavailable"));
    assert!(info.dialog.report().contains(&session.key.native_id));
    // Tab moved focus to Copy; Enter activates that button, not Close.
    assert_eq!(
        handle_key(&mut browser, &mut view, key(KeyCode::Enter)),
        Action::CopyInformation
    );
    handle_key(&mut browser, &mut view, key(KeyCode::Tab));
    assert_eq!(
        handle_key(&mut browser, &mut view, key(KeyCode::Enter)),
        Action::CloseInformation
    );
    assert!(view.info.is_none());
    assert_eq!(view.focus, 1);
    handle_key(&mut browser, &mut view, key(KeyCode::Char('i')));
    assert!(view.info.is_none());
    browser.selected = selected;
    view.search_query.clear();
    for close in [KeyCode::Esc, KeyCode::Char('i')] {
        handle_key(&mut browser, &mut view, key(KeyCode::Char('i')));
        assert_eq!(
            handle_key(&mut browser, &mut view, key(close)),
            Action::CloseInformation
        );
    }
    handle_key(&mut browser, &mut view, key(KeyCode::Char('?')));
    view.help_selected = view
        .help_entries
        .as_ref()
        .unwrap()
        .iter()
        .position(|e| e.label == "Session information")
        .unwrap();
    handle_key(&mut browser, &mut view, key(KeyCode::Enter));
    assert!(view.info.is_some());
    assert!(!view.help);
}

#[tokio::test]
async fn border_hint_and_searchable_menu_follow_focus() {
    use ratatui::{Terminal, backend::TestBackend};
    use tracr::tui::draw;
    let browser = loaded().await;
    for width in [36, 80, 140, 240] {
        for focus in [0, 1] {
            let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
            let mut view = workspace_view(focus);
            terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
            let lines = screen_lines(&terminal);
            let hints: Vec<_> = lines.iter().filter(|row| row.contains('?')).collect();
            assert_eq!(hints.len(), 1, "{lines:?}");
            assert!(hints[0].contains("? Actions ╯"), "{}", hints[0]);
            assert!(!hints[0].contains("Quit") && !hints[0].contains("Move"));
            if width >= 80 {
                view.help = true;
                view.help_query = "Move".into();
                terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
                let text: String = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect();
                assert_eq!(text.contains("Move session"), focus == 1);
                assert_eq!(text.contains("Move folder"), focus == 1);
            }
        }
    }
}

#[tokio::test]
async fn idle_color_is_shared_by_sessions_search_and_info() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend, style::Color};
    use tracr::tui::{draw, handle_key};
    let mut browser = loaded().await;
    let mut idle = browser.all().into_iter().find(|s| !s.archived).unwrap();
    idle.cwd = Some(PathBuf::from("/project/child"));
    let mut other = idle.clone();
    other.key.native_id = "other".into();
    other.archived = true;
    browser.begin_refresh();
    browser.apply(Update::Page {
        generation: browser.generation,
        source: 0,
        sessions: vec![idle.clone(), other.clone()],
        warnings: vec![],
    });
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: None,
    });
    browser.sources[0]
        .live
        .insert(idle.key.clone(), RuntimeStatus::Idle);
    browser.sources[0]
        .live
        .insert(other.key.clone(), RuntimeStatus::Running);
    let parent = FolderFilter::Path(PathBuf::from("/project"));
    assert_eq!(browser.folder_activity(&parent), RuntimeStatus::Idle);
    browser.include_archived = true;
    assert_eq!(browser.folder_activity(&parent), RuntimeStatus::Running);
    browser.sources[0].live.insert(
        idle.key.clone(),
        RuntimeStatus::Waiting {
            approval: true,
            input: false,
        },
    );
    assert!(matches!(
        browser.folder_activity(&parent),
        RuntimeStatus::Waiting { .. }
    ));
    browser.include_archived = false;
    browser.sources[0]
        .live
        .insert(idle.key.clone(), RuntimeStatus::Idle);
    browser.open_folder(idle.cwd.clone().unwrap());
    browser.selected = Some(idle.key.clone());
    let mut view = workspace_view(1);
    let mut terminal = Terminal::new(TestBackend::new(160, 40)).unwrap();
    let pale = Color::Rgb(255, 255, 170);
    for surface in 0..3 {
        if surface == 1 {
            view.drawer_open = false;
            view.focus = 1;
            view.editing = true;
        }
        if surface == 2 {
            view.editing = false;
            handle_key(
                &mut browser,
                &mut view,
                KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
            );
        }
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let buffer = terminal.backend().buffer();
        assert!(
            buffer
                .content
                .iter()
                .any(|cell| cell.symbol() == "I" && cell.fg == pale),
            "surface {surface}"
        );
    }
    browser.sources[0]
        .live
        .insert(idle.key.clone(), RuntimeStatus::Unloaded);
    assert_eq!(browser.folder_activity(&parent), RuntimeStatus::Unknown);
}

#[tokio::test]
async fn status_uses_one_row_only_when_needed_without_displacing_hint() {
    use ratatui::{Terminal, backend::TestBackend};
    use tracr::tui::draw;
    let browser = loaded().await;
    for width in [36, 140, 240] {
        for focus in [0, 1] {
            let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
            let mut view = workspace_view(focus);
            for message in [
                "界".repeat(width as usize),
                "Long diagnostic ".repeat(30),
                String::new(),
            ] {
                view.message = Some(message.clone());
                terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
                let lines = screen_lines(&terminal);
                assert_eq!(lines.iter().filter(|line| line.contains('?')).count(), 1);
                if !message.is_empty() {
                    let prefix = if message.starts_with('界') {
                        "界 "
                    } else {
                        "Long diagnostic"
                    };
                    assert_eq!(
                        lines.iter().filter(|line| line.contains(prefix)).count(),
                        1,
                        "{lines:?}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn linked_checkout_is_projected_under_repository_and_aggregates_sessions() {
    let mut browser = loaded().await;
    browser.include_archived = true;
    let mut records = browser.all();
    records.truncate(2);
    records[0].cwd = Some("/scratch/feature/src".into());
    records[1].cwd = Some("/projects/app/src".into());
    let statuses = std::collections::BTreeMap::from([
        (
            records[0].key.clone(),
            RuntimeStatus::Waiting {
                approval: false,
                input: true,
            },
        ),
        (records[1].key.clone(), RuntimeStatus::Idle),
    ]);
    browser.begin_refresh();
    browser.apply(Update::Page {
        generation: browser.generation,
        source: 0,
        sessions: records,
        warnings: vec![],
    });
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: None,
    });
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: Default::default(),
        generation: browser.generation,
        source: 0,
        statuses,
        folders: Default::default(),
        sessions: Default::default(),
        error: None,
    });
    let wt = |path: &str, branch: &str, status| tracr::git::Worktree {
        path: path.into(),
        head: None,
        branch: Some(format!("refs/heads/{branch}")),
        bare: false,
        locked: false,
        branch_status: Some(status),
        prunable: false,
    };
    browser.install_repository(tracr::git::Repository {
        remote_name: None,
        common_dir: "/projects/app/.git".into(),
        git_dir: "/projects/app/.git".into(),
        worktrees: vec![
            wt("/projects/app", "topic", tracr::git::BranchStatus::Open),
            wt(
                "/scratch/feature",
                "master",
                tracr::git::BranchStatus::Default,
            ),
        ],
    });
    for (path, root) in [
        ("/scratch/feature", "/scratch/feature"),
        ("/scratch/feature/src", "/scratch/feature"),
        ("/projects/app", "/projects/app"),
        ("/projects/app/src", "/projects/app"),
    ] {
        let repository = browser.repositories.values().next().unwrap().clone();
        browser.apply_ownership(
            browser.git_generation,
            path.into(),
            tracr::git_discovery::Outcome::Repository {
                repository: tracr::git::Directory {
                    common_dir: repository.common_dir,
                    git_dir: repository.git_dir,
                },
                root: Some(root.into()),
            },
        );
    }
    browser.open_folder("/scratch/feature".into());
    assert_eq!(browser.visible().len(), 1);
    let rows = browser.folder_rows();
    let group = rows
        .iter()
        .position(|r| r.filter == FolderFilter::Path("/projects/app".into()))
        .unwrap();
    let feature = rows
        .iter()
        .position(|r| r.filter == FolderFilter::Path("/scratch/feature".into()))
        .unwrap();
    assert!(
        !rows
            .iter()
            .any(|r| r.filter == FolderFilter::Path("/scratch".into()))
    );
    assert_eq!(feature, group + 1);
    assert!(rows[feature].label.starts_with("◇ "));
    assert!(!rows.iter().any(|r| r.label.starts_with("Worktrees")));
    assert_eq!(rows[feature].depth, rows[group].depth + 1);
    assert_eq!(rows[feature].count, 1);
    assert_eq!(rows[feature].status_counts.waiting, 1);
    assert_eq!(rows[feature].status_counts.idle, 0);
    assert_eq!(rows[group].count, 2);
    assert_eq!(rows[group].status_counts.waiting, 1);
    assert_eq!(rows[group].status_counts.idle, 1);
    {
        use ratatui::{Terminal, backend::TestBackend, style::Color};
        use tracr::tui::{View, draw};
        let view = View {
            drawer_open: true,
            dialog_area: true,
            focus: 0,
            ..Default::default()
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let buffer = terminal.backend().buffer();
        let lines: Vec<String> = buffer
            .content
            .chunks(100)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect();
        assert!(
            lines.iter().any(|line| line
                .trim_end_matches([' ', '┃', '│', '🮇'])
                .ends_with("⑂ app")),
            "{}",
            lines.join("\n")
        );
        assert!(lines.iter().any(|line| {
            line.trim_end_matches([' ', '┃', '│', '🮇'])
                .ends_with("⑃ master")
        }));
        for label in ["⑂ app", "⑃ master"] {
            let (line, _) = lines
                .iter()
                .enumerate()
                .find(|(_, line)| line.trim_end_matches([' ', '┃', '│', '🮇']).ends_with(label))
                .unwrap();
            let glyph = buffer.content[line * 100..(line + 1) * 100]
                .iter()
                .find(|cell| label.starts_with(cell.symbol()) && cell.symbol() != " ")
                .unwrap();
            assert_eq!(
                glyph.fg,
                if label == "⑃ master" {
                    Color::Red
                } else {
                    Color::Rgb(190, 160, 255)
                }
            );
            assert_eq!(
                glyph.modifier.contains(ratatui::style::Modifier::DIM),
                label == "⑃ master"
            );
            let orange_text: String = buffer.content[line * 100..(line + 1) * 100]
                .iter()
                .filter(|cell| cell.fg == Color::Rgb(255, 165, 0))
                .map(|cell| cell.symbol())
                .collect();
            assert_eq!(orange_text.trim(), label.split_once(' ').unwrap().1);
        }
    }
    browser.expanded.insert("/scratch/feature".into());
    let expanded_rows = browser.folder_rows();
    let child = expanded_rows
        .iter()
        .find(|r| r.filter == FolderFilter::Path("/scratch/feature/src".into()))
        .unwrap();
    assert_eq!(child.depth, rows[feature].depth + 1);
    assert_eq!(child.status_counts, rows[feature].status_counts);
    browser.expanded.remove(&PathBuf::from("/scratch/feature"));
    assert!(
        !browser
            .folder_rows()
            .iter()
            .any(|r| r.filter == FolderFilter::Path("/scratch/feature/src".into()))
    );
    browser.expanded.remove(&PathBuf::from("/projects/app"));
    assert!(
        !browser
            .folder_rows()
            .iter()
            .any(|r| r.filter == FolderFilter::Path("/scratch/feature".into()))
    );
    browser.expanded.insert("/projects/app".into());

    assert_eq!(
        rows.iter()
            .filter(|r| r.filter == FolderFilter::Path("/scratch/feature".into()))
            .count(),
        1
    );
    browser.open_folder("/projects/app".into());
    assert_eq!(browser.visible().len(), 1);
}

#[test]
fn worktrees_follow_graph_order_without_moving_the_project_or_selection() {
    let mut browser = Browser::new(vec![]);
    let id = PathBuf::from("/project/.git");
    let wt = |path: &str, head: &str| tracr::git::Worktree {
        path: path.into(),
        head: Some(head.into()),
        branch: Some(format!("refs/heads/{head}")),
        bare: false,
        locked: false,
        branch_status: None,
        prunable: false,
    };
    browser.install_repository(tracr::git::Repository {
        remote_name: None,
        common_dir: id.clone(),
        git_dir: id.clone(),
        worktrees: vec![
            wt("/project", "main"),
            wt("/a", "older"),
            wt("/b", "newer"),
            wt("/c", "newer"),
            wt("/d", "unloaded"),
        ],
    });
    browser.expanded.insert("/project".into());
    browser.open_folder("/a/src".into());
    browser.select_folder(FolderFilter::Path("/a".into()));
    let paths = |browser: &Browser| {
        browser
            .folder_rows()
            .into_iter()
            .filter_map(|row| match row.filter {
                FolderFilter::Path(path) if path != Path::new("/") => Some(path),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    browser.order_worktrees(id.clone(), 1, ["newer", "main", "older"].into_iter());
    assert_eq!(
        paths(&browser),
        ["/project", "/b", "/c", "/a", "/a/src", "/d"].map(PathBuf::from)
    );
    assert_eq!(browser.folder, FolderFilter::Path("/a".into()));
    assert_eq!(
        browser.repositories[&id].worktrees[0].path,
        Path::new("/project")
    );

    // A new graph snapshot reorders whole subtrees, retaining expansion and selection.
    browser.order_worktrees(id.clone(), 2, ["older", "newer", "main"].into_iter());
    assert_eq!(
        paths(&browser),
        ["/project", "/a", "/a/src", "/b", "/c", "/d"].map(PathBuf::from)
    );
    browser.order_worktrees("/other/.git".into(), 3, ["newer", "older"].into_iter());
    assert_eq!(paths(&browser)[1], Path::new("/a"));
    assert_eq!(browser.folder, FolderFilter::Path("/a".into()));
}

#[tokio::test]
async fn ownership_refresh_preserves_stale_membership_and_rejects_old_results() {
    let mut browser = loaded().await;
    let path: PathBuf = "/project".into();
    let repo = tracr::git::Repository {
        remote_name: None,
        common_dir: "/project/.git".into(),
        git_dir: "/project/.git".into(),
        worktrees: vec![],
    };
    browser.apply_ownership(
        0,
        path.clone(),
        tracr::git_discovery::Outcome::Repository {
            repository: tracr::git::Directory {
                common_dir: repo.common_dir,
                git_dir: repo.git_dir,
            },
            root: Some(path.clone()),
        },
    );
    browser.invalidate_git();
    assert!(browser.ownership[&path].stale());
    assert!(browser.ownership[&path].effective().is_some());
    browser.apply_ownership(
        0,
        path.clone(),
        tracr::git_discovery::Outcome::NotRepository,
    );
    assert!(browser.ownership[&path].outcome.is_none());
    browser.apply_ownership(
        1,
        path.clone(),
        tracr::git_discovery::Outcome::Unavailable("unmounted".into()),
    );
    assert!(matches!(
        browser.ownership[&path].effective(),
        Some(tracr::git_discovery::Outcome::Repository { .. })
    ));
    browser.apply_ownership(
        1,
        path.clone(),
        tracr::git_discovery::Outcome::NotRepository,
    );
    assert!(matches!(
        browser.ownership[&path].effective(),
        Some(tracr::git_discovery::Outcome::NotRepository)
    ));
}

#[tokio::test]
async fn retirement_requires_conclusive_results_and_rejects_late_inventory() {
    use tracr::git_discovery::Outcome;
    let mut browser = loaded().await;
    let root: PathBuf = "/work/project".into();
    let id: PathBuf = "/work/project/.git".into();
    let repo = tracr::git::Repository {
        remote_name: None,
        common_dir: id.clone(),
        git_dir: id.clone(),
        worktrees: vec![],
    };
    browser.install_repository(repo.clone());
    browser.apply_ownership(
        0,
        root.clone(),
        Outcome::Repository {
            repository: tracr::git::Directory {
                common_dir: id.clone(),
                git_dir: id.clone(),
            },
            root: Some(root.clone()),
        },
    );
    browser.invalidate_git();
    assert!(browser.retire_repositories().is_empty());
    browser.apply_ownership(1, root.clone(), Outcome::Unavailable("offline".into()));
    assert!(browser.retire_repositories().is_empty());
    browser.apply_ownership(1, root, Outcome::NotRepository);
    assert_eq!(browser.retire_repositories(), vec![id.clone()]);
    browser.apply_inventory(1, id.clone(), Ok(repo));
    assert!(!browser.repositories.contains_key(&id));
}

#[tokio::test]
async fn inventory_failure_and_recovery_render_staleness_without_losing_worktrees() {
    use ratatui::{Terminal, backend::TestBackend};
    use tracr::tui::{View, draw};
    let mut browser = loaded().await;
    let id: PathBuf = "/projects/app/.git".into();
    let wt = |path: &str| tracr::git::Worktree {
        path: path.into(),
        head: None,
        branch: None,
        bare: false,
        locked: false,
        branch_status: None,
        prunable: false,
    };
    let repo = tracr::git::Repository {
        remote_name: None,
        common_dir: id.clone(),
        git_dir: id.clone(),
        worktrees: vec![wt("/projects/app"), wt("/scratch/feature")],
    };
    browser.install_repository(repo.clone());
    browser.open_folder("/projects/app".into());
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    for failed in [true, false] {
        let result = if failed {
            Err("inventory unavailable".into())
        } else {
            Ok(repo.clone())
        };
        browser.apply_inventory(browser.git_generation, id.clone(), result);
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &browser,
                    &View {
                        drawer_open: true,
                        dialog_area: true,
                        focus: 0,
                        ..View::default()
                    },
                )
            })
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert_eq!(text.contains("[stale]"), failed);
        assert!(text.contains("─ ◇ detached HEAD"));
        assert_eq!(browser.repositories[&id].worktrees.len(), 2);
    }
}

#[tokio::test]
async fn removed_worktree_recovers_physical_session_or_project() {
    for missing in [false, true] {
        let mut browser = loaded().await;
        let mut session = browser.all().remove(0);
        session.archived = false;
        session.cwd = Some("/scratch/feature".into());
        let selected = session.key.clone();
        browser.begin_refresh();
        browser.apply(Update::Page {
            generation: browser.generation,
            source: 0,
            sessions: vec![session],
            warnings: vec![],
        });
        browser.apply(Update::Finished {
            generation: browser.generation,
            source: 0,
            error: None,
        });
        browser.folders.insert(
            "/scratch/feature".into(),
            tracr::domain::FolderStatus::Available,
        );
        let id: PathBuf = "/projects/app/.git".into();
        let wt = |path: &str| tracr::git::Worktree {
            path: path.into(),
            head: None,
            branch: None,
            bare: false,
            locked: false,
            branch_status: None,
            prunable: false,
        };
        let mut repo = tracr::git::Repository {
            remote_name: None,
            common_dir: id.clone(),
            git_dir: id.clone(),
            worktrees: vec![wt("/projects/app"), wt("/scratch/feature")],
        };
        browser.install_repository(repo.clone());
        browser.open_folder("/scratch/feature".into());
        browser.selected = Some(selected.clone());
        if missing {
            browser.initial_folder = None;
            browser.folders.insert(
                "/scratch/feature".into(),
                tracr::domain::FolderStatus::Unlinked,
            );
        }
        let ancestors = browser.navigation_ancestors();
        repo.worktrees.pop();
        browser.apply_inventory(browser.git_generation, id, Ok(repo));
        browser.recover_navigation(&ancestors, Some(selected.clone()));
        if missing {
            assert_eq!(browser.folder, FolderFilter::Path("/projects/app".into()));
        } else {
            assert_eq!(
                browser.folder,
                FolderFilter::Path("/scratch/feature".into())
            );
            assert_eq!(browser.selected, Some(selected));
        }
        assert!(
            browser
                .folder_rows()
                .iter()
                .any(|r| r.filter == browser.folder)
        );
    }
}

#[tokio::test]
async fn mixed_checkout_results_keep_repository_until_all_paths_are_conclusive() {
    use tracr::git_discovery::Outcome;
    for reverse in [false, true] {
        let mut browser = loaded().await;
        let id: PathBuf = "/project/.git".into();
        let paths: Vec<PathBuf> = vec!["/project".into(), "/linked".into()];
        let owned = |path: &PathBuf| Outcome::Repository {
            repository: tracr::git::Directory {
                common_dir: id.clone(),
                git_dir: id.clone(),
            },
            root: Some(path.clone()),
        };
        browser.install_repository(tracr::git::Repository {
            remote_name: None,
            common_dir: id.clone(),
            git_dir: id.clone(),
            worktrees: vec![],
        });
        for path in &paths {
            browser.apply_ownership(0, path.clone(), owned(path));
        }
        browser.invalidate_git();
        let mut updates = vec![
            (paths[0].clone(), Outcome::Unavailable("offline".into())),
            (paths[1].clone(), owned(&paths[1])),
        ];
        if reverse {
            updates.reverse();
        }
        for (path, result) in updates {
            browser.apply_ownership(1, path, result);
            assert!(browser.retire_repositories().is_empty());
        }
        assert!(browser.ownership[&paths[0]].stale());
        assert!(matches!(
            browser.ownership[&paths[0]].effective(),
            Some(Outcome::Repository { .. })
        ));
        browser.apply_ownership(1, paths[1].clone(), Outcome::NotRepository);
        assert!(browser.retire_repositories().is_empty());
        browser.apply_ownership(1, paths[0].clone(), Outcome::NotRepository);
        assert_eq!(browser.retire_repositories(), vec![id]);
    }
}

#[tokio::test]
async fn inventory_refresh_preserves_collapsed_projects_and_session_focus() {
    use ratatui::{Terminal, backend::TestBackend};
    use tracr::tui::{View, draw};
    let mut browser = loaded().await;
    let session = browser
        .all()
        .into_iter()
        .find(|s| !s.archived && s.cwd.is_some())
        .unwrap();
    browser.open_folder(session.cwd.clone().unwrap());
    browser.selected = Some(session.key.clone());
    let original_folder = browser.folder.clone();
    let wt = |path: &str| tracr::git::Worktree {
        path: path.into(),
        head: None,
        branch: None,
        bare: false,
        locked: false,
        branch_status: None,
        prunable: false,
    };
    let repos: Vec<_> = ["/project", "/other"]
        .into_iter()
        .map(|path| tracr::git::Repository {
            remote_name: None,
            common_dir: PathBuf::from(path).join(".git"),
            git_dir: PathBuf::from(path).join(".git"),
            worktrees: vec![wt(path), wt(&format!("{path}-linked"))],
        })
        .collect();
    for repo in &repos {
        browser.install_repository(repo.clone());
    }
    browser.expanded.remove(&PathBuf::from("/project"));
    browser.expanded.remove(&PathBuf::from("/other"));
    let expanded = browser.expanded.clone();
    let view = View {
        focus: 1,
        ..View::default()
    };
    let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
    for repo in repos {
        let ancestors = browser.navigation_ancestors();
        let selected = browser.selected.clone();
        browser.apply_inventory(browser.git_generation, repo.common_dir.clone(), Ok(repo));
        browser.recover_navigation(&ancestors, selected);
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        assert!(!browser.expanded.contains(&PathBuf::from("/project")));
        assert!(!browser.expanded.contains(&PathBuf::from("/other")));
        assert_eq!(browser.expanded, expanded);
        assert_eq!(browser.folder, original_folder);
        assert_eq!(browser.selected, Some(session.key.clone()));
        assert_eq!(view.focus, 1);
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(!text.contains("project-linked"));
        assert!(!text.contains("other-linked"));
    }
}

#[tokio::test]
async fn worktree_labels_and_scope_titles_use_repository_identity() {
    use tracr::git_discovery::Outcome;
    let mut browser = loaded().await;
    let id: PathBuf = "/project/.git".into();
    let wt = |path: &str, branch: Option<&str>| tracr::git::Worktree {
        path: path.into(),
        head: Some("abcdef1234567890".into()),
        branch: branch.map(str::to_owned),
        bare: false,
        locked: false,
        branch_status: None,
        prunable: false,
    };
    browser.install_repository(tracr::git::Repository {
        remote_name: None,
        common_dir: id.clone(),
        git_dir: id.clone(),
        worktrees: vec![
            wt("/project", Some("refs/heads/main")),
            wt("/unimportant-name", Some("refs/heads/feature/login")),
            wt("/detached-name", None),
        ],
    });
    for path in ["/project", "/unimportant-name"] {
        browser.apply_ownership(
            browser.git_generation,
            path.into(),
            Outcome::Repository {
                repository: tracr::git::Directory {
                    common_dir: id.clone(),
                    git_dir: id.clone(),
                },
                root: Some(path.into()),
            },
        );
    }
    for path in [
        "/project",
        "/unimportant-name",
        "/unimportant-name/src",
        "/detached-name",
    ] {
        browser.folder = FolderFilter::Path(path.into());
        assert_eq!(browser.scope_label(), "Sessions");
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 40)).unwrap();
        terminal
            .draw(|frame| tracr::tui::draw(frame, &browser, &workspace_view(1)))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains(&format!("New session in {path}")));
    }
    let rows = browser.folder_rows();
    assert_eq!(
        rows.iter()
            .find(|r| r.filter == FolderFilter::Path("/unimportant-name".into()))
            .unwrap()
            .label,
        "◇ feature/login"
    );
    assert_eq!(
        rows.iter()
            .find(|r| r.filter == FolderFilter::Path("/detached-name".into()))
            .unwrap()
            .label,
        "◇ detached HEAD abcdef1"
    );
    browser.invalidate_git();
    browser.folder = FolderFilter::Path("/unimportant-name".into());
    assert_eq!(browser.scope_label(), "Sessions");
}

#[tokio::test]
async fn folder_names_use_the_available_width() {
    use ratatui::{Terminal, backend::TestBackend};
    use tracr::tui::{View, draw};
    let mut browser = loaded().await;
    let path: PathBuf = format!(
        "/parent/long-parent/another-parent/deep/feature-with-界界-{}",
        "a-very-long-name-".repeat(8)
    )
    .into();
    browser.open_folder(path.clone());
    let mut records = browser.all();
    records[0].cwd = Some(path.clone());
    records[0].archived = false;
    let key = records[0].key.clone();
    browser.begin_refresh();
    browser.apply(Update::Page {
        generation: browser.generation,
        source: 0,
        sessions: records,
        warnings: vec![],
    });
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: None,
    });
    browser.apply(Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: Default::default(),
        generation: browser.generation,
        source: 0,
        statuses: std::collections::BTreeMap::from([(key, RuntimeStatus::Error)]),
        folders: Default::default(),
        sessions: Default::default(),
        error: None,
    });
    let view = View {
        focus: 0,
        drawer_open: true,
        dialog_area: true,
        ..View::default()
    };
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    for (width, height) in [(100u16, 40), (140, 40), (160, 40), (240, 40), (80, 9)] {
        browser.folder = FolderFilter::Path(path.clone());
        terminal.backend_mut().resize(width, height);
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let lines = screen_lines(&terminal);
        let heading = lines.iter().find(|row| row.contains("╭Projects")).unwrap();
        let right = heading.chars().position(|c| c == '╮').unwrap();
        let (y, selected) = lines
            .iter()
            .enumerate()
            .find(|(_, row)| row.contains("│> "))
            .unwrap();
        assert!(selected.contains("feature-with-界"), "{selected}");
        let buffer = terminal.backend().buffer();
        let track = lines.iter().any(|line| line.contains('🮇'));
        assert_eq!(
            buffer[((right - 1 - usize::from(track)) as u16, y as u16)].symbol(),
            "…",
            "{selected}"
        );
        browser.folder = FolderFilter::Unlinked;
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let after = screen_lines(&terminal);
        let selected_after = after
            .iter()
            .find(|line| line.contains("Unlinked folders"))
            .unwrap();
        assert!(
            selected_after
                .trim_end_matches([' ', '┃', '│', '🮇'])
                .ends_with("Unlinked folders")
        );
    }
}

#[tokio::test]
async fn workspace_session_content_stays_inside_the_modal() {
    use ratatui::{Terminal, backend::TestBackend};
    use tracr::tui::draw;
    let mut browser = loaded().await;
    let mut session = browser
        .all()
        .into_iter()
        .find(|s| !s.archived && s.cwd.is_some())
        .unwrap();
    session.title = "Long session title ".repeat(50);
    browser.open_folder(session.cwd.clone().unwrap());
    browser.begin_refresh();
    browser.apply(Update::Page {
        generation: browser.generation,
        source: 0,
        sessions: vec![session],
        warnings: vec![],
    });
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: None,
    });
    for empty in [false, true] {
        if empty {
            browser.folder = FolderFilter::Path("/empty-padding-fixture".into());
        }
        for width in [80, 100, 140] {
            let mut terminal = Terminal::new(TestBackend::new(width, 40)).unwrap();
            terminal
                .draw(|frame| draw(frame, &browser, &workspace_view(1)))
                .unwrap();
            let rows = screen_lines(&terminal);
            assert!(rows.iter().any(|row| row.contains("╭Projects")));
            assert_eq!(
                rows.iter().any(|row| row.contains("Long session title")),
                !empty
            );
            let buffer = terminal.backend().buffer();
            for y in 1..37 {
                assert_eq!(buffer[(width - 1, y)].symbol(), " ");
                assert_eq!(buffer[(width - 2, y)].symbol(), " ");
            }
        }
    }
}

#[tokio::test]
async fn identical_provider_updates_do_not_invalidate_the_browser() {
    let mut browser = loaded().await;
    let update = || Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: Default::default(),
        generation: 0,
        source: 0,
        statuses: std::collections::BTreeMap::new(),
        folders: Default::default(),
        sessions: Default::default(),
        error: None,
    };
    let generation = browser.generation;
    let live = |statuses| Update::Live {
        poll_started: std::time::Instant::now(),
        unsaved: Default::default(),
        titles: Default::default(),
        generation,
        source: 0,
        statuses,
        folders: Default::default(),
        sessions: Default::default(),
        error: None,
    };
    browser.apply(live(std::collections::BTreeMap::new()));
    assert!(!browser.update_changes(&live(std::collections::BTreeMap::new())));
    let key = browser.all()[0].key.clone();
    let statuses = std::collections::BTreeMap::from([(key, RuntimeStatus::Idle)]);
    assert!(browser.update_changes(&live(statuses.clone())));
    browser.apply(live(statuses.clone()));
    assert!(!browser.update_changes(&live(statuses)));
    if generation != 0 {
        assert!(!browser.update_changes(&update()));
    }
    let folder = || Update::Folder {
        generation,
        path: "/test".into(),
        status: tracr::domain::FolderStatus::Available,
    };
    browser.apply(folder());
    assert!(!browser.update_changes(&folder()));
}

#[tokio::test]
async fn focused_tree_and_search_follow_worktree_projection() {
    let mut browser = loaded().await;
    let template = browser.all()[0].clone();
    let paths = [
        "/project",
        "/project/src",
        "/external/work",
        "/external/work/deep",
        "/unrelated",
        "/project/archive",
    ];
    let sessions: Vec<_> = paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let mut session = template.clone();
            session.key.native_id = format!("focus-{index}");
            session.title = format!("Focus test {index}");
            session.cwd = Some((*path).into());
            session.archived = index == 5;
            session
        })
        .collect();
    browser.begin_refresh();
    browser.apply(Update::Page {
        generation: browser.generation,
        source: 0,
        sessions,
        warnings: vec![],
    });
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: None,
    });
    let wt = |path: &str| tracr::git::Worktree {
        path: path.into(),
        head: None,
        branch: None,
        bare: false,
        locked: false,
        branch_status: None,
        prunable: false,
    };
    browser.install_repository(tracr::git::Repository {
        remote_name: None,
        common_dir: "/project/.git".into(),
        git_dir: "/project/.git".into(),
        worktrees: vec![wt("/project"), wt("/external/work")],
    });
    browser.open_folder("/project".into());
    let expanded = browser.expanded.clone();
    browser.toggle_folder_focus();
    assert_eq!(browser.focus_root.as_deref(), Some(Path::new("/project")));
    let rows = browser.folder_rows();
    assert_eq!(rows[0].filter, FolderFilter::Path("/project".into()));
    assert_eq!(rows[0].depth, 0);
    assert!(
        rows.iter()
            .any(|r| r.filter == FolderFilter::Path("/external/work".into()))
    );
    assert!(rows.iter().all(|r| matches!(&r.filter, FolderFilter::Path(path) if browser.path_in_subtree(path, Path::new("/project")))));
    assert_eq!(browser.search_results("Focus").len(), 4);
    assert_eq!(browser.visible().len(), 1);
    browser.expanded.remove(Path::new("/project"));
    assert_eq!(browser.folder_rows().len(), 1);
    assert_eq!(browser.search_results("Focus").len(), 4);
    browser.include_archived = true;
    assert_eq!(browser.search_results("").len(), 5);
    browser.select_folder(FolderFilter::Path("/external/work/deep".into()));
    assert!(browser.focus_root.is_some());
    browser.toggle_folder_focus();
    assert_eq!(
        browser.folder,
        FolderFilter::Path("/external/work/deep".into())
    );
    assert_eq!(browser.expanded.len(), expanded.len() - 1);
    // Focusing inside a projected worktree must reveal its root even with main
    // checkout and physical ancestors collapsed.
    browser.toggle_folder_focus();
    browser.expanded.clear();
    let rows = browser.folder_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].filter, browser.folder);
    assert_eq!(rows[0].depth, 0);
    browser
        .folders
        .insert("/external/work/deep".into(), FolderStatus::Unlinked);
    browser.recover_navigation(&[], None);
    assert_eq!(
        browser.folder,
        FolderFilter::Path("/external/work/deep".into())
    );
    browser.select_folder(FolderFilter::Path("/unrelated".into()));
    assert!(browser.focus_root.is_none());
    assert!(browser.focus_notice.is_some());
}

#[tokio::test]
async fn focused_folder_ui_shows_scope_and_blocks_navigation_above_root() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend};
    use tracr::tui::{View, draw, handle_key};
    let mut browser = loaded().await;
    browser.open_folder("/focused/project".into());
    let mut view = View {
        focus: 0,
        drawer_open: true,
        dialog_area: true,
        ..View::default()
    };
    handle_key(
        &mut browser,
        &mut view,
        KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT),
    );
    assert!(browser.focus_root.is_none()); // Alt+F is no longer folder zoom.
    let choose_zoom = |browser: &mut Browser, view: &mut View, label: &str| {
        handle_key(browser, view, KeyCode::Char('?').into());
        for c in label.chars() {
            handle_key(browser, view, KeyCode::Char(c).into());
        }
        handle_key(browser, view, KeyCode::Enter.into());
    };
    choose_zoom(&mut browser, &mut view, "Zoom into selected folder");
    assert!(browser.focus_root.is_some());
    for _ in 0..3 {
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
        );
    }
    assert_eq!(
        browser.folder,
        FolderFilter::Path("/focused/project".into())
    );
    let mut terminal = Terminal::new(TestBackend::new(160, 30)).unwrap();
    terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
    let text = |terminal: &Terminal<TestBackend>| {
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };
    assert!(text(&terminal).contains("Type to filter · /focused/project"));
    assert!(text(&terminal).contains("> project"));
    assert!(!text(&terminal).contains("z Exit zoom"));
    let mut narrow = Terminal::new(TestBackend::new(36, 14)).unwrap();
    narrow.draw(|frame| draw(frame, &browser, &view)).unwrap();
    assert!(text(&narrow).contains("> project"));
    handle_key(
        &mut browser,
        &mut view,
        KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT),
    );
    terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
    assert!(!view.workspace_sessions);
    assert!(text(&terminal).contains("Open a workspace first."));
    assert!(browser.focus_root.is_some());
    view.terminals.get_mut().active = Some(7);
    handle_key(
        &mut browser,
        &mut view,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    );
    assert!(!view.drawer_open);
    handle_key(
        &mut browser,
        &mut view,
        KeyEvent::new(KeyCode::Char('`'), KeyModifiers::ALT),
    );
    handle_key(
        &mut browser,
        &mut view,
        KeyEvent::new(KeyCode::Left, KeyModifiers::ALT),
    );
    assert_eq!(view.focus, 0);
    choose_zoom(&mut browser, &mut view, "Zoom out of folder");
    assert!(browser.focus_root.is_none());
    terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
    assert!(
        screen_lines(&terminal)
            .iter()
            .any(|line| line.trim_matches([' ', '│']) == "Type to filter")
    );
}

#[tokio::test]
async fn interactive_worktree_launch_requires_the_selected_daemon() {
    use std::{
        fs,
        os::unix::{fs::PermissionsExt, net::UnixListener},
        process::Command,
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(root)
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@localhost",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "base",
    ]);
    git(&["worktree", "add", "-b", "feature", "linked"]);
    let cwd = root.join("linked/sub");
    fs::create_dir(&cwd).unwrap();
    let home = root.join("home");
    fs::create_dir_all(home.join("app-server-control")).unwrap();
    let binary = root.join("codex");
    let spec = SourceSpec::Codex {
        binary: binary.clone(),
        source: SourceConfig {
            id: source_id(&ProviderId("codex".into()), &home),
            home: home.clone(),
        },
    };
    assert!(spec.prepare_new(&cwd).is_ok());
    assert!(spec.prepare_interactive_new(root).await.is_ok());
    assert!(spec.prepare_interactive_new(&cwd).await.is_err());
    // The fake start publishes the control socket in the selected home.
    let _listener = UnixListener::bind(root.join("ready")).unwrap();
    fs::write(&binary, r#"#!/bin/sh
test "$*" = "app-server daemon start" && ln -s ../../ready "$CODEX_HOME/app-server-control/app-server-control.sock"
"#).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..2 {
        let command = spec.prepare_interactive_new(&cwd).await.unwrap();
        assert_eq!(
            command
                .args
                .windows(2)
                .filter(|a| a[0] == "--remote" && a[1] == "unix://")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn nested_worktrees_share_projected_ancestry_for_rows_counts_and_search() {
    let mut browser = loaded().await;
    let mut record = browser.all()[0].clone();
    record.cwd = Some("/elsewhere/inner/src".into());
    record.archived = false;
    browser.begin_refresh();
    browser.apply(Update::Page {
        generation: browser.generation,
        source: 0,
        sessions: vec![record],
        warnings: vec![],
    });
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: None,
    });

    install_linked_checkout(&mut browser, "/project", "/external/outer", "outer");
    install_linked_checkout(
        &mut browser,
        "/external/outer/nested",
        "/elsewhere/inner",
        "inner",
    );
    browser.open_folder("/elsewhere/inner/src".into());
    let rows = browser.folder_rows();
    let ancestry = [
        "/",
        "/project",
        "/external/outer",
        "/external/outer/nested",
        "/elsewhere/inner",
        "/elsewhere/inner/src",
    ];
    for (depth, path) in ancestry.iter().enumerate() {
        let matching: Vec<_> = rows
            .iter()
            .filter(|row| row.filter == FolderFilter::Path((*path).into()))
            .collect();
        assert_eq!(matching.len(), 1, "{path}");
        let row = matching[0];
        assert_eq!((row.depth, row.count), (depth, 1));
        assert_eq!(row.has_children, depth + 1 < ancestry.len());
        assert_eq!(row.label.starts_with("◇ "), matches!(depth, 2 | 4));
        browser.select_folder(row.filter.clone());
        assert_eq!(browser.search_results("").len(), 1, "{path}");
    }
    for physical in ["/external", "/elsewhere"] {
        assert!(!browser.path_in_subtree(Path::new(ancestry[5]), Path::new(physical)));
        assert!(
            !rows
                .iter()
                .any(|row| row.filter == FolderFilter::Path(physical.into()))
        );
    }
    browser.select_folder(FolderFilter::Path(ancestry[2].into()));
    browser.toggle_folder_focus();
    assert_eq!(browser.folder_rows().len(), 4);
    browser.expanded.remove(Path::new(ancestry[3]));
    assert_eq!(browser.folder_rows().len(), 2);
    assert_eq!(browser.search_results("").len(), 1);
}

fn install_linked_checkout(browser: &mut Browser, main: &str, linked: &str, name: &str) {
    let wt = |path: &str, branch: &str| tracr::git::Worktree {
        path: path.into(),
        head: None,
        branch: Some(format!("refs/heads/{branch}")),
        bare: false,
        locked: false,
        branch_status: None,
        prunable: false,
    };
    browser.install_repository(tracr::git::Repository {
        remote_name: None,
        common_dir: Path::new(main).join(".git"),
        git_dir: Path::new(main).join(".git"),
        worktrees: vec![wt(main, "main"), wt(linked, name)],
    });
}

#[tokio::test]
async fn project_results_group_git_checkouts_and_preserve_exact_non_git_workspaces() {
    let mut browser = loaded().await;
    let template = browser.all()[0].clone();
    let sessions = [
        ("/parent/backend/nested", false),
        ("/other/linked/session-dir", false),
        ("/outside/workspace", false),
        ("/outside/workspace", true),
        ("/outside/workspace/subspace", true),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (path, archived))| {
        let mut session = template.clone();
        session.key.native_id = i.to_string();
        session.title = "session-title".into();
        session.cwd = Some(path.into());
        session.archived = archived;
        session
    })
    .collect();
    browser.begin_refresh();
    browser.apply(Update::Page {
        generation: browser.generation,
        source: 0,
        sessions,
        warnings: vec![],
    });
    browser.apply(Update::Finished {
        generation: browser.generation,
        source: 0,
        error: None,
    });
    install_linked_checkout(
        &mut browser,
        "/parent/backend",
        "/other/linked",
        "topic-branch",
    );
    install_linked_checkout(
        &mut browser,
        "/empty/no-remote",
        "/other/second",
        "topic-branch",
    );
    browser.expanded.clear();
    browser.focus_root = Some("/unrelated".into());
    let paths = |browser: &Browser, query: &str| {
        browser
            .project_results(query)
            .into_iter()
            .map(|row| row.root)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        paths(&browser, ""),
        [
            Path::new("/parent/backend"),
            Path::new("/empty/no-remote"),
            Path::new("/outside/workspace")
        ]
    );
    for excluded in [
        "nested",
        "parent",
        "topic-branch",
        "linked",
        "outside",
        "session",
    ] {
        assert!(paths(&browser, excluded).is_empty(), "{excluded}");
    }
    browser.include_archived = true;
    assert_eq!(
        paths(&browser, "PACE"),
        [
            Path::new("/outside/workspace/subspace"),
            Path::new("/outside/workspace")
        ]
    );
}

#[test]
fn mutually_nested_projects_keep_each_checkout_reachable_once() {
    let mut browser = Browser::new(vec![]);
    install_linked_checkout(&mut browser, "/a/main", "/b", "b");
    install_linked_checkout(&mut browser, "/b/main", "/a", "a");
    browser.open_folder("/b/main".into());
    let paths: Vec<_> = browser
        .folder_rows()
        .into_iter()
        .filter_map(|row| match row.filter {
            FolderFilter::Path(path) => Some(path),
            _ => None,
        })
        .collect();
    assert_eq!(
        paths,
        ["/", "/a", "/a/main", "/b", "/b/main"].map(PathBuf::from)
    );
}
