use clap::{Parser, Subcommand, builder::TypedValueParser};
use serde::Serialize;
use std::{io::IsTerminal, path::PathBuf, process::ExitCode};
use tracr::{
    browser::{Browser, Discovery, SourceDiagnostic, SourceSpec},
    config::{self, Environment},
    domain::{FolderStatus, SessionSummary, classify_folder},
};

#[derive(Parser)]
#[command(
    version,
    about = "Browse coding-agent sessions by folder",
    subcommand_precedence_over_arg = true
)]
struct Cli {
    /// Open the workspace for this folder.
    #[arg(value_name = "PATH", value_parser = clap::builder::OsStringValueParser::new().try_map(parse_folder))]
    path: Option<PathBuf>,
    /// Open a synthetic session catalog.
    #[arg(long, conflicts_with = "codex_home")]
    fixture: Option<PathBuf>,
    /// Include archived sessions when opening the terminal interface.
    #[arg(long)]
    include_archived: bool,
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[arg(long, global = true)]
    codex_home: Vec<PathBuf>,
    #[arg(long, global = true, default_value = "codex")]
    codex_bin: PathBuf,
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(Subcommand)]
enum Command {
    /// Preview or move every saved conversation in a checkout (JSON output).
    MoveWorktreeSessions {
        #[arg(long, value_parser = clap::builder::OsStringValueParser::new().try_map(parse_folder))]
        from: PathBuf,
        #[arg(long, value_parser = clap::builder::OsStringValueParser::new().try_map(parse_folder))]
        to: PathBuf,
        #[arg(long)]
        dry_run: bool,
        /// JSON is always emitted.
        #[arg(long)]
        json: bool,
    },
    /// Inspect and resume interrupted session moves (JSON output).
    Recover {
        #[command(subcommand)]
        command: tracr::move_session::recovery::Command,
    },
    /// Manage the bundled Codex skill (JSON output).
    Skill {
        #[command(subcommand)]
        command: tracr::skill::Command,
    },
    /// Resolve a session's verified controlling window (JSON output).
    SessionWindow { session_id: String },
    /// Print the folder displayed in a Hyprland window.
    ViewFolder {
        #[arg(long)]
        window: String,
    },
    /// Move a session's directory association, detecting its owner automatically (JSON output).
    MoveSession {
        /// Exact native session ID, as shown by list --json.
        session_id: String,
        #[arg(value_parser = clap::builder::OsStringValueParser::new().try_map(parse_folder))]
        destination: PathBuf,
        /// Require the shared Codex daemon to own the session before starting a move.
        #[arg(long)]
        live: bool,
        /// Move the conversation and its managed descendants together.
        #[arg(long)]
        family: bool,
        /// Require the session to start in this directory (or already be at destination).
        #[arg(long, value_parser = clap::builder::OsStringValueParser::new().try_map(parse_folder))]
        from: Option<PathBuf>,
        /// Validate selection and settings without changing the directory.
        #[arg(long)]
        dry_run: bool,
        /// Close only the hosted clients matching this --dry-run token after a verified move.
        #[arg(long, conflicts_with = "dry_run")]
        end_clients: Option<String>,
        /// Interrupt only the child work reviewed in a --family --dry-run preview.
        #[arg(long, requires = "family", conflicts_with = "dry_run")]
        stop_blockers: Option<String>,
    },
    /// Report worktrees and live agent activity as JSON.
    Worktrees {
        #[arg(value_name = "PATH", value_parser = clap::builder::OsStringValueParser::new().try_map(parse_folder))]
        path: Option<PathBuf>,
        /// Print a human-readable table instead of JSON.
        #[arg(long)]
        text: bool,
    },
    /// Configure a checkout preview without opening the terminal interface.
    Preview {
        #[command(subcommand)]
        command: PreviewCommand,
    },
    /// List session metadata without opening the terminal interface.
    List {
        #[arg(long, conflicts_with = "codex_home")]
        fixture: Option<PathBuf>,
        #[arg(long)]
        include_archived: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum PreviewCommand {
    /// Save an executable and arguments for this worktree only (JSON output).
    Set {
        /// Select the checkout containing this directory (defaults to the current directory).
        #[arg(long, value_parser = clap::builder::OsStringValueParser::new().try_map(parse_folder))]
        worktree: Option<PathBuf>,
        /// Pass the executable and its arguments after --.
        #[arg(last = true, required = true, num_args = 1.., value_name = "COMMAND")]
        arguments: Vec<String>,
    },
}

fn parse_folder(value: std::ffi::OsString) -> Result<PathBuf, String> {
    let path = PathBuf::from(&value);
    if value.is_empty() {
        return Err("folder path must not be empty".into());
    }
    if std::fs::metadata(&path).is_ok_and(|metadata| !metadata.is_dir()) {
        return Err("expected a folder path, but this path is not a directory".into());
    }
    Ok(path)
}

#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    session: SessionSummary,
    folder_status: FolderStatus,
}
#[derive(Serialize)]
struct Output {
    sessions: Vec<Row>,
    complete: bool,
    error: Option<String>,
    sources: Vec<SourceDiagnostic>,
}

async fn run(cli: Cli, launched: std::time::Instant) -> Result<u8, Box<dyn std::error::Error>> {
    if let Some(Command::SessionWindow { session_id }) = &cli.command {
        let report = tracr::terminal_host::session_window(session_id);
        println!("{}", serde_json::to_string(&report)?);
        return Ok(if report.success() { 0 } else { 1 });
    }
    if let Some(Command::ViewFolder { window }) = &cli.command {
        use std::io::Write;
        let Some(folder) = tracr::terminal_host::view_folder(window) else {
            return Ok(1);
        };
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(folder.as_os_str().as_encoded_bytes())?;
        stdout.write_all(b"\n")?;
        return Ok(0);
    }
    let trace = if cli.command.is_none()
        && let Some(directory) = std::env::var_os("TRACR_STARTUP_TRACE_DIR")
        && !directory.is_empty()
    {
        match tracr::startup_trace::Trace::open(std::path::Path::new(&directory), launched) {
            Ok(trace) => trace,
            Err(error) => {
                eprintln!("tracr: could not open startup trace: {error}");
                Default::default()
            }
        }
    } else {
        Default::default()
    };
    trace.mark("launch", None);
    let env = Environment::capture()?;
    let command = cli.command;
    if let Some(Command::Skill { command }) = command {
        println!("{}", tracr::skill::run(command, &env, &cli.codex_home)?);
        return Ok(0);
    }
    if let Some(Command::Preview {
        command: PreviewCommand::Set {
            worktree,
            arguments,
        },
    }) = command
    {
        let path = worktree.as_deref().unwrap_or(&env.cwd);
        let config = env.config_path(cli.config.as_deref())?;
        let root = tracr::checkout_preview::set_override(path, &config, arguments.clone()).await?;
        println!(
            "{}",
            serde_json::json!({ "worktree": root, "command": arguments })
        );
        return Ok(0);
    }
    let (config, browser_settings) = if command.is_none()
        && cli.config.is_none()
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
    {
        let (config, settings) = config::resolve_browser(&env, &cli.codex_home)?;
        (config, Some(settings))
    } else {
        (
            config::resolve(&env, cli.config.as_deref(), &cli.codex_home)?,
            None,
        )
    };
    if let Some(Command::MoveWorktreeSessions {
        from, to, dry_run, ..
    }) = command
    {
        let binary = if cli.codex_bin.components().count() > 1 {
            config::absolute_path(&cli.codex_bin, &env.cwd)?
        } else {
            cli.codex_bin
        };
        let report = tracr::move_worktree::run(
            &binary,
            &config.codex_sources,
            &config.state_dir,
            &env.cwd.join(from),
            &env.cwd.join(to),
            dry_run,
        )
        .await;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(if report["error"].is_null() { 0 } else { 1 });
    }
    if let Some(Command::Recover { command }) = command {
        let binary = if cli.codex_bin.components().count() > 1 {
            config::absolute_path(&cli.codex_bin, &env.cwd)?
        } else {
            cli.codex_bin
        };
        let report = tracr::move_session::recovery::run(
            &binary,
            &config.codex_sources,
            &config.state_dir,
            command,
        )
        .await?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(0);
    }
    if let Some(Command::MoveSession {
        session_id,
        destination,
        live,
        family,
        from,
        dry_run,
        end_clients,
        stop_blockers,
    }) = &command
    {
        let binary = if cli.codex_bin.components().count() > 1 {
            config::absolute_path(&cli.codex_bin, &env.cwd)?
        } else {
            cli.codex_bin
        };
        let request = tracr::move_session::Request {
            id: session_id.clone(),
            target: config::absolute_path(destination, &env.cwd)?,
            from: from
                .as_deref()
                .map(|p| config::absolute_path(p, &env.cwd))
                .transpose()?,
            family: *family,
            live: *live,
            dry_run: *dry_run,
            end_clients: end_clients.clone(),
            stop_blockers: stop_blockers.clone(),
        };
        let report =
            tracr::move_session::run(&binary, config.codex_sources, &config.state_dir, request)
                .await;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(if report.success() { 0 } else { 1 });
    }
    if let Some(Command::Worktrees { path, text }) = &command {
        let path = config::absolute_path(path.as_deref().unwrap_or(&env.cwd), &env.cwd)?;
        let binary = if cli.codex_bin.components().count() > 1 {
            config::absolute_path(&cli.codex_bin, &env.cwd)?
        } else {
            cli.codex_bin
        };
        let report = tracr::worktree_report::collect(&path, &binary, config.codex_sources).await;
        report.print(*text)?;
        return Ok(if report.complete { 0 } else { 1 });
    }
    let (fixture, include_archived) = match &command {
        Some(Command::List {
            fixture,
            include_archived,
            ..
        }) => (fixture, *include_archived),
        None => (&cli.fixture, cli.include_archived),
        _ => unreachable!(),
    };
    let binary = if cli.codex_bin.components().count() > 1 {
        config::absolute_path(&cli.codex_bin, &env.cwd)?
    } else {
        cli.codex_bin
    };
    let specs = if let Some(path) = fixture {
        vec![SourceSpec::Fixture(config::absolute_path(path, &env.cwd)?)]
    } else {
        config
            .codex_sources
            .into_iter()
            .map(|source| SourceSpec::Codex {
                binary: binary.clone(),
                source,
            })
            .collect()
    };
    let mut browser = Browser::new(specs);
    browser.include_archived = include_archived;
    if command.is_none() {
        let state_path = config.state_dir.join("browser-state.json");
        browser.requested_workspace = cli
            .path
            .as_deref()
            .map(|path| config::absolute_path(path, &env.cwd))
            .transpose()?;
        let remembered = if fixture.is_none() && browser.requested_workspace.is_none() {
            match tracr::state::load(&state_path) {
                Ok(folder) => folder,
                Err(error) => {
                    browser.state_warning = Some(error);
                    None
                }
            }
        } else {
            None
        };
        let launch_folder = browser
            .requested_workspace
            .clone()
            .unwrap_or_else(|| env.cwd.clone());
        let folder = remembered.unwrap_or_else(|| launch_folder.clone());
        let saved_focus = if fixture.is_none() {
            match tracr::state::load_focus(&state_path, &launch_folder) {
                Ok(focus) => focus,
                Err(error) => {
                    browser.state_warning = Some(error);
                    None
                }
            }
        } else {
            None
        };
        let focus = saved_focus.flatten();
        browser.open_folder(focus.clone().unwrap_or(folder));
        browser.focus_root = focus;
        browser.launch_folder = Some(launch_folder);
        if fixture.is_none() {
            browser.state_path = Some(state_path);
        }
    }
    match command {
        None => {
            trace.mark("browser_configured", Some(browser.specs.len()));
            tracr::tui::run_with_browser_settings(
                browser,
                trace,
                Some(config.config_path),
                browser_settings,
            )
            .await?;
            Ok(tracr::dev_reload::exit_code())
        }
        Some(Command::List { json, .. }) => {
            let mut discovery = Discovery::new();
            discovery.refresh(&mut browser);
            while browser.loading() {
                let update = discovery
                    .rx
                    .recv()
                    .await
                    .ok_or("discovery stopped unexpectedly")?;
                browser.apply(update);
            }
            let (sessions, sources) = browser.cli_inventory().await;
            let complete = sources.iter().all(|s| s.complete);
            let errors: Vec<_> = sources
                .iter()
                .filter(|s| !s.complete)
                .map(|s| {
                    format!(
                        "{}: {}",
                        s.source,
                        s.error.clone().unwrap_or_else(|| s.warnings.join("; "))
                    )
                })
                .collect();
            // CLI has no interactive input to block; classify each unique folder once.
            let mut folders = std::collections::BTreeMap::new();
            for session in &sessions {
                if let Some(path) = &session.cwd {
                    folders
                        .entry(path.clone())
                        .or_insert_with(|| classify_folder(Some(path)));
                }
            }
            let output = Output {
                sessions: sessions
                    .into_iter()
                    .map(|session| Row {
                        folder_status: session
                            .cwd
                            .as_ref()
                            .and_then(|p| folders.get(p))
                            .cloned()
                            .unwrap_or(FolderStatus::Unknown),
                        session,
                    })
                    .collect(),
                complete,
                error: (!errors.is_empty()).then(|| errors.join("; ")),
                sources,
            };
            discovery.close(&mut browser).await;
            if json {
                println!("{}", serde_json::to_string_pretty(&output)?);
            } else {
                println!("TITLE\tDIRECTORY\tARCHIVED");
                for row in &output.sessions {
                    println!(
                        "{:?}\t{:?}\t{}",
                        row.session.title, row.session.cwd, row.session.archived
                    );
                }
                if let Some(error) = &output.error {
                    eprintln!(
                        "tracr: incomplete inventory: {}",
                        tracr::browser::safe_text(error)
                    );
                }
            }
            Ok(if complete { 0 } else { 1 })
        }
        _ => unreachable!(),
    }
}
// Rust and ConPTY launch executables directly. npm installs a batch shim on
// PATH and ships the native executable inside its platform-specific package.
#[cfg(windows)]
fn windows_codex_binary(requested: PathBuf) -> PathBuf {
    if requested != std::path::Path::new("codex") {
        return requested;
    }
    let Some(path) = std::env::var_os("PATH") else {
        return requested;
    };
    for dir in std::env::split_paths(&path) {
        if !dir.is_absolute() {
            continue;
        }
        let exe = dir.join("codex.exe");
        if exe.is_file() {
            return exe;
        }
        if dir.join("codex.cmd").is_file() {
            let package = dir.join("node_modules/@openai/codex");
            let (npm_arch, target) = if cfg!(target_arch = "aarch64") {
                ("arm64", "aarch64")
            } else {
                ("x64", "x86_64")
            };
            let vendor = format!("vendor/{target}-pc-windows-msvc");
            for base in [
                package.join(format!("node_modules/@openai/codex-win32-{npm_arch}")),
                package,
            ] {
                for subdir in ["bin", "codex"] {
                    let exe = base.join(&vendor).join(subdir).join("codex.exe");
                    if exe.is_file() {
                        return exe;
                    }
                }
            }
            return dir.join("codex.cmd");
        }
    }
    requested
}
fn main() -> ExitCode {
    // Keep the detached host on a small dedicated runtime.
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--terminal-host-internal"))
    {
        return match terminal_host_main() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("tracr: {error}");
                ExitCode::FAILURE
            }
        };
    }
    window_main()
}

#[tokio::main(flavor = "current_thread")]
async fn terminal_host_main() -> std::io::Result<()> {
    tracr::terminal_host::run().await
}

#[tokio::main]
async fn window_main() -> ExitCode {
    let launched = std::time::Instant::now();
    let cli = Cli::parse();
    #[cfg(windows)]
    let cli = Cli {
        codex_bin: windows_codex_binary(cli.codex_bin),
        ..cli
    };
    // Validate after global arguments have propagated from the parent command.
    // Clap's subcommand conflict check alone misses --codex-home before `list`.
    let fixture = cli.fixture.is_some()
        || matches!(
            &cli.command,
            Some(Command::List {
                fixture: Some(_),
                ..
            })
        );
    let conflict = if cli.command.is_some()
        && (cli.path.is_some() || cli.fixture.is_some() || cli.include_archived)
    {
        Some(
            "PATH, --fixture, and --include-archived before a subcommand apply only to the terminal interface",
        )
    } else if fixture && !cli.codex_home.is_empty() {
        Some("--fixture cannot be combined with --codex-home")
    } else {
        None
    };
    if let Some(message) = conflict {
        use clap::CommandFactory;
        Cli::command()
            .error(clap::error::ErrorKind::ArgumentConflict, message)
            .exit();
    }
    let worktree_text = match &cli.command {
        Some(Command::Worktrees { text, .. }) => Some(*text),
        _ => None,
    };
    let json_command = matches!(
        &cli.command,
        Some(
            Command::MoveWorktreeSessions { .. } | Command::Recover { .. } | Command::Skill { .. }
        )
    );
    let move_destination = match &cli.command {
        Some(Command::MoveSession { destination, .. }) => Some(destination.clone()),
        _ => None,
    };
    match run(cli, launched).await {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            if let Some(destination) = move_destination {
                let report = tracr::move_session::Report::failure(destination, error.to_string());
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).expect("serialize report")
                );
            } else if json_command {
                println!(
                    "{}",
                    serde_json::json!({"schema_version":1, "status":"error", "error":error.to_string()})
                );
            } else if let Some(text) = worktree_text {
                let _ = tracr::worktree_report::Report::failure(error.to_string()).print(text);
            } else {
                eprintln!("tracr: {}", tracr::browser::safe_text(&error.to_string()));
            }
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folder_arguments_preserve_commands_and_boundaries() {
        for path in [
            ".",
            "../project",
            "/missing/project",
            "a b",
            "./list",
            "foo/../bar/",
        ] {
            assert_eq!(
                Cli::try_parse_from(["tracr", path]).unwrap().path,
                Some(path.into())
            );
            let fixture = Cli::try_parse_from([
                "tracr",
                path,
                "--fixture",
                "catalog.json",
                "--include-archived",
            ])
            .unwrap();
            assert_eq!(fixture.path, Some(path.into()));
            assert_eq!(fixture.fixture, Some("catalog.json".into()));
            assert!(fixture.include_archived);
            assert!(fixture.command.is_none());
        }
        assert!(matches!(
            Cli::try_parse_from(["tracr", "list"]).unwrap().command,
            Some(Command::List { .. })
        ));
        assert_eq!(
            Cli::try_parse_from(["tracr", "--", "-folder"])
                .unwrap()
                .path,
            Some("-folder".into())
        );
        use clap::CommandFactory;
        assert!(Cli::command().find_subcommand("browse").is_none());
        for args in [
            vec!["tracr", ""],
            vec!["tracr", "browse", "."],
            vec!["tracr", "one", "two"],
            vec!["tracr", "list", "."],
            vec!["tracr", "Cargo.toml"],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
    }
}
