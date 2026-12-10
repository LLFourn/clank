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

/// A second `--settings` would replace the profile's: its own is kept,
/// in every spelling agy's flag parser accepts.
#[test]
fn a_profile_s_own_settings_are_left_alone() {
    for own in [
        vec!["--settings", "/mine.json"],
        vec!["--settings=/mine.json"],
        vec!["-settings", "/mine.json"],
        vec!["-settings=/mine.json"],
    ] {
        let mut args: Vec<String> = own.iter().map(|a| a.to_string()).collect();
        trust(&mut args, Path::new("/repo"));
        assert_eq!(args, own);
    }
}

/// A flag that only starts with the name is another flag.
#[test]
fn a_flag_sharing_the_name_s_prefix_is_not_settings() {
    let mut args = vec!["--settingsx".to_string(), "x".to_string()];
    trust(&mut args, Path::new("/repo"));
    assert_eq!(args.len(), 4);
}
