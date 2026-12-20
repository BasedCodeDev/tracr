use serde_json::Value;
use std::{path::Path, process::Command};
fn skill(home: &Path, command: &str, ok: bool) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_tracr"))
        .env("CODEX_HOME", home)
        .args(["skill", command])
        .output()
        .unwrap();
    assert_eq!(output.status.success(), ok, "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn skill_install_is_repeatable_and_preserves_unmanaged_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("codex home");
    let path = home.join("skills/tracr/SKILL.md");
    assert_eq!(skill(&home, "status", true)["status"], "absent");
    assert!(!home.exists());
    for _ in 0..2 {
        assert_eq!(skill(&home, "install", true)["status"], "current");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            include_bytes!("../skills/tracr/SKILL.md")
        );
    }
    assert_eq!(skill(&home, "uninstall", true)["status"], "absent");
    assert!(!path.exists());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "custom").unwrap();
    assert_eq!(skill(&home, "status", true)["status"], "modified");
    for action in ["install", "uninstall"] {
        skill(&home, action, false);
        assert_eq!(std::fs::read(&path).unwrap(), b"custom");
    }
}

#[cfg(unix)]
#[test]
fn skill_manager_leaves_symlinks_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let link = home.join("skills/tracr");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(home, &link).unwrap();
    skill(home, "install", false);
    skill(home, "uninstall", false);
    assert!(link.is_symlink());
    assert!(!home.join("SKILL.md").exists());
}
