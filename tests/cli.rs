use std::process::Command;

#[test]
fn help_and_default_are_inert_and_explain_manual_start() {
    for args in [vec![], vec!["--help"], vec!["-h"]] {
        let result = Command::new(env!("CARGO_BIN_EXE_mouse-profiles"))
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success());
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(text.contains("--run"));
        assert!(text.contains("--native-smoke"));
        assert!(text.contains("No startup settings are changed"));
        assert!(text.contains("intentionally follow focus"));
    }
}

#[test]
fn version_and_invalid_commands_exit_without_starting_remapper() {
    let result = Command::new(env!("CARGO_BIN_EXE_mouse-profiles"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap().trim(),
        "mouse-profiles 0.1.0"
    );
    for args in [
        vec!["--invalid"],
        vec!["--run", "--invalid"],
        vec!["--raw-observer"],
        vec!["--raw-observer", "invalid", "0"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_mouse-profiles"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
    }
}

#[cfg(windows)]
#[test]
fn internal_observer_requires_an_existing_owned_parent_window() {
    let result = Command::new(env!("CARGO_BIN_EXE_mouse-profiles"))
        .args(["--raw-observer", "0", "0"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8(result.stderr).unwrap().contains("Invalid keyboard raw observer owner"));
}
