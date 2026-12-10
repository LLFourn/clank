//! How `clank agent start` composes an `agy` argv. Each shape here was run
//! against agy 1.5.25 in a scratch pty (2026-12-07): a fresh launch with
//! [`trust`] and [`PROMPT_FLAG`] showed no trust prompt, ran its turn and
//! fired SessionStart; `--conversation <id>` with the same flags resumed
//! that conversation, whose hooks named the same id, and fired no
//! SessionStart.

use std::path::Path;

/// The interactive initial prompt. agy's TUI takes no prompt positional.
pub(super) const PROMPT_FLAG: &str = "-i";

const SETTINGS_FLAG: &str = "--settings";

pub(super) fn resume_args(conversation: &str) -> Vec<String> {
    vec!["--conversation".into(), conversation.into()]
}

/// Trust `workspace` for this session only. agy asks before it reads a
/// workspace it has not been told to trust, and a trusted repository does
/// not cover a worktree nested in it; `--settings` is never saved, so the
/// person's own trust list is untouched. A profile that passes its own
/// `--settings`, in any spelling agy accepts, keeps it: a second one
/// would replace it.
pub(super) fn trust(args: &mut Vec<String>, workspace: &Path) {
    if args.iter().any(|a| names_settings(a)) {
        return;
    }
    args.push(SETTINGS_FLAG.into());
    args.push(serde_json::json!({"trustedWorkspaces": [workspace.to_string_lossy()]}).to_string());
}

/// agy parses flags with Go's `flag` package, which takes one or two
/// dashes and the value as the next argument or after `=`; agy 1.5.27
/// accepted all four spellings.
fn names_settings(arg: &str) -> bool {
    let name = arg.split_once('=').map_or(arg, |(name, _)| name);
    name == SETTINGS_FLAG || name == &SETTINGS_FLAG[1..]
}

#[cfg(test)]
#[path = "agy_launch_tests.rs"]
mod tests;
