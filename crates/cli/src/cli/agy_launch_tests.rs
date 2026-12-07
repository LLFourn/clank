use super::*;

#[test]
fn trust_names_the_workspace_for_this_session_only() {
    let mut args = vec!["--model".to_string(), "m".to_string()];
    trust(&mut args, Path::new("/repo/.clank/worktrees/a b"));
    assert_eq!(
        args,
        [
            "--model",
            "m",
            "--settings",
            r#"{"trustedWorkspaces":["/repo/.clank/worktrees/a b"]}"#
        ]
    );
}

/// agy takes one `--settings`: a profile's own is kept, not doubled.
#[test]
fn a_profile_s_own_settings_are_left_alone() {
    let mut args = vec!["--settings".to_string(), "/mine.json".to_string()];
    trust(&mut args, Path::new("/repo"));
    assert_eq!(args, ["--settings", "/mine.json"]);
}
