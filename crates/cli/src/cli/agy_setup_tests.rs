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

/// agy settings as a person keeps them: a model, trusted folders, and
/// rules of their own beside the ones clank adds.
fn user_settings() -> Value {
    serde_json::json!({
        "model": "Gemini Neon (Low)",
        "trustedWorkspaces": ["/work/a"],
        "permissions": {"allow": ["command(git status)"], "deny": ["command(rm)"]},
    })
}

/// Setup adds the `clank` rule after the person's own, keeps every other
/// setting, and a second run changes nothing.
#[test]
fn setup_allows_clank_beside_the_user_s_settings_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(&path, serde_json::to_string(&user_settings()).unwrap()).unwrap();
    assert!(!rule_ready(&path).unwrap());
    let mut summary = Vec::new();
    install_rule(&path, false, &mut summary).unwrap();
    assert!(summary[0].starts_with("  merge"), "{summary:?}");
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let mut want = user_settings();
    want["permissions"]["allow"] = serde_json::json!(["command(git status)", ALLOW_RULE]);
    assert_eq!(written, want);
    assert!(rule_ready(&path).unwrap());
    let once = std::fs::read_to_string(&path).unwrap();
    let mut summary = Vec::new();
    install_rule(&path, false, &mut summary).unwrap();
    assert!(summary[0].starts_with("  ok"), "{summary:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), once);
}

/// With no settings file, or none of agy's permissions in it, setup
/// writes only the rule; a dry run writes nothing.
#[test]
fn setup_creates_the_rule_where_there_are_no_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("antigravity-cli/settings.json");
    install_rule(&path, true, &mut Vec::new()).unwrap();
    assert!(!path.exists());
    install_rule(&path, false, &mut Vec::new()).unwrap();
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        written,
        serde_json::json!({"permissions": {"allow": [ALLOW_RULE]}})
    );
    let bare = dir.path().join("bare.json");
    std::fs::write(&bare, r#"{"model":"m"}"#).unwrap();
    install_rule(&bare, false, &mut Vec::new()).unwrap();
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&bare).unwrap()).unwrap();
    assert_eq!(
        written,
        serde_json::json!({"model": "m", "permissions": {"allow": [ALLOW_RULE]}})
    );
}

/// A `deny` or `ask` rule the person wrote for clank, or for one clank
/// command, stops setup before it writes; one for another command does
/// not, nor does a command merely starting with the letters `clank`.
#[test]
fn setup_never_allows_what_the_user_restricted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    for (list, rule) in [
        ("deny", "command(clank)"),
        ("ask", "command(clank)"),
        ("ask", "command(clank send)"),
    ] {
        let mut settings = user_settings();
        settings["permissions"][list] = serde_json::json!(["command(ls)", rule]);
        let text = serde_json::to_string(&settings).unwrap();
        std::fs::write(&path, &text).unwrap();
        let error = install_rule(&path, false, &mut Vec::new()).unwrap_err();
        assert!(format!("{error:#}").contains(rule), "{error:#}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert!(rule_ready(&path).is_err());
    }
    let mut settings = user_settings();
    settings["permissions"]["ask"] = serde_json::json!(["command(clanky)"]);
    std::fs::write(&path, serde_json::to_string(&settings).unwrap()).unwrap();
    install_rule(&path, false, &mut Vec::new()).unwrap();
    assert!(rule_ready(&path).unwrap());
}

/// agy keeps its CLI settings beside its customization root.
#[test]
fn the_settings_sit_beside_the_customization_root() {
    assert_eq!(
        settings_path(std::path::Path::new("/home/u/.gemini/config")),
        std::path::Path::new("/home/u/.gemini/antigravity-cli/settings.json")
    );
}
