use std::process::{Command, Stdio};

#[test]
fn lookup_from_noninteractive_process_reports_missing_host_as_json() {
    let runtime = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tracr"))
        .args(["session-window", "known-session"])
        .env("XDG_RUNTIME_DIR", runtime.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json, serde_json::json!({"status": "missing"}));
    assert!(!runtime.path().join("tracr").exists());
}
