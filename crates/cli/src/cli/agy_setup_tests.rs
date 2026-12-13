use super::*;

/// A `hooks.json` holding the user's own named hooks, one of them with
/// fields clank never writes.
fn users() -> Value {
    serde_json::json!({
        "lint-checker": {
            "PostToolUse": [{"matcher": "run_command",
                "hooks": [{"type": "command", "command": "./lint.sh", "timeout": 10}]}]
        },
        "safety-gate": {
            "enabled": false,
            "Stop": [{"command": "./gate.sh"}]
        }
    })
}

#[test]
fn setup_merges_its_named_hook_beside_the_user_s() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hooks.json");
    std::fs::write(&path, serde_json::to_string(&users()).unwrap()).unwrap();
    assert!(!ready(&path).unwrap());
    install_hooks(&path, false, &mut Vec::new()).unwrap();
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let mut want = users();
    want[HOOK_NAME] = owned();
    assert_eq!(written, want);
    assert!(ready(&path).unwrap());
}

/// A second run changes nothing, and an older clank hook of the same name
/// is replaced whole rather than added to.
#[test]
fn setup_is_idempotent_and_replaces_its_own_old_hook() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hooks.json");
    let mut old = users();
    old[HOOK_NAME] = serde_json::json!({"Stop": [{"command": "clank stop-hook --tool agy",
        "timeout": 30}]});
    std::fs::write(&path, serde_json::to_string(&old).unwrap()).unwrap();
    install_hooks(&path, false, &mut Vec::new()).unwrap();
    let once = std::fs::read_to_string(&path).unwrap();
    let mut summary = Vec::new();
    install_hooks(&path, false, &mut summary).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), once);
    assert!(summary[0].starts_with("  ok"), "{summary:?}");
    let written: Value = serde_json::from_str(&once).unwrap();
    assert_eq!(written[HOOK_NAME], owned());
}

/// What agy runs: the one command on both events, a SessionStart inside
/// its short budget and a Stop under the handoff's ceiling, never the
/// parked-Stop one.
#[test]
fn the_named_hook_runs_the_agy_adapter_on_both_events() {
    let hook = owned();
    for (event, timeout) in [
        ("SessionStart", 15),
        ("Stop", crate::cli::handoff_hook::RUNNER_TIMEOUT_SECS),
    ] {
        assert_eq!(
            hook[event],
            serde_json::json!([{"type": "command", "command": COMMAND, "timeout": timeout}]),
            "{event}"
        );
    }
    const { assert!(crate::cli::handoff_hook::RUNNER_TIMEOUT_SECS < 60) };
    assert_eq!(
        crate::cli::setup::clank_hook_args(&hook["Stop"][0]),
        Some(vec!["--tool".to_string(), "agy".to_string()])
    );
}

#[test]
fn a_missing_file_is_created_and_a_dry_run_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config/hooks.json");
    install_hooks(&path, true, &mut Vec::new()).unwrap();
    assert!(!path.exists());
    install_hooks(&path, false, &mut Vec::new()).unwrap();
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(written, serde_json::json!({HOOK_NAME: owned()}));
}

#[test]
fn a_hooks_file_that_is_not_an_object_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hooks.json");
    std::fs::write(&path, "[]").unwrap();
    assert!(install_hooks(&path, false, &mut Vec::new()).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[]");
}
