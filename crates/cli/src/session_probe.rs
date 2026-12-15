//! Is a tool's session still resumable?
//!
//! One probe, shared by every caller that is about to hand a session
//! id to a tool. `clank open` and `clank fork` asked the same question
//! and answered it differently — open checked, fork did not — which is
//! how a dangling binding reached `--resume` and launched nothing
//! (fork-stale-binding-launches-fresh).

use std::path::{Path, PathBuf};

use clank_core::agent_config::LaunchConfig;
use clank_core::vocab::Tool;

/// The HOME whose session stores a pane launched under `launch` in `repo`
/// reads: the profile's `HOME` (a relative one is the pane's, under
/// `repo`), else `caller`'s. A session is looked for where the launch that
/// resumes or forks it will look.
pub(crate) fn store_home(
    launch: Option<&LaunchConfig>,
    repo: &Path,
    caller: Option<&Path>,
) -> Option<PathBuf> {
    match launch.and_then(|l| l.env.get("HOME")) {
        Some(home) => Some(repo.join(home)),
        None => caller.map(Path::to_path_buf),
    }
}

/// Where `tool`, launched in `repo` under `launch`, keeps the sessions
/// [`session_jsonl_exists`] looks for: Claude's store as its launch pins
/// it ([`crate::cli::setup::ClaudeProfile`]), every other tool's HOME
/// ([`store_home`]). `None` when it cannot be told.
pub(crate) fn store_root(
    tool: &Tool,
    launch: Option<&LaunchConfig>,
    repo: &Path,
    caller: &dyn crate::agent_env::Ambient,
) -> Option<PathBuf> {
    match tool {
        Tool::Claude => crate::cli::setup::ClaudeProfile::of(repo, launch, caller)
            .ok()
            .map(|profile| profile.store()),
        _ => store_home(launch, repo, caller.home().as_deref()),
    }
}

/// Whether `session_id` is in the store [`store_root`] names. `None` = the
/// tool's store can't be probed yet — never conflated with "session gone"
/// (codex e5d0880).
pub(crate) fn session_jsonl_exists(
    tool: &Tool,
    session_id: &str,
    store: Option<&Path>,
) -> Option<bool> {
    // opencode's store can't be probed until opencode-agent-tool M2:
    // UNKNOWN unconditionally — with or without a HOME, a valid
    // binding must never read as "definitely gone" (codex 5764fcf).
    if matches!(tool, Tool::OpenCode) {
        return None;
    }
    // No store keeps the pre-existing "not resumable" answer for the
    // probeable tools.
    let Some(store) = store else {
        return Some(false);
    };
    match tool {
        Tool::Claude => Some(claude_session_jsonl_exists(store, session_id)),
        Tool::Codex => Some(codex_session_jsonl_exists(store, session_id)),
        Tool::Grok => Some(grok_session_dir_exists(store, session_id)),
        Tool::OpenCode => None, // unreachable; kept exhaustive
        Tool::Agy => Some(agy_conversation_exists(store, session_id)),
    }
}

/// agy 1.5.25 keeps each conversation it creates as
/// `~/.gemini/antigravity-cli/conversations/<id>.db`, and resumed one of
/// those by `--conversation <id>`.
fn agy_conversation_exists(home: &Path, session_id: &str) -> bool {
    home.join(".gemini/antigravity-cli/conversations")
        .join(format!("{session_id}.db"))
        .is_file()
}

/// Grok stores sessions as `~/.grok/sessions/<encoded-cwd>/<id>/`
/// directories (no per-session jsonl at a fixed depth); the session
/// is resumable iff its dir exists under any cwd group.
fn grok_session_dir_exists(home: &Path, session_id: &str) -> bool {
    let root = home.join(".grok").join("sessions");
    let Ok(groups) = std::fs::read_dir(&root) else {
        return false;
    };
    groups.flatten().any(|g| g.path().join(session_id).is_dir())
}

fn claude_session_jsonl_exists(store: &Path, session_id: &str) -> bool {
    let projects = store.join("projects");
    let Ok(entries) = std::fs::read_dir(&projects) else {
        return false;
    };
    let file_name = format!("{session_id}.jsonl");
    for entry in entries.flatten() {
        if entry.path().join(&file_name).is_file() {
            return true;
        }
    }
    false
}

fn codex_session_jsonl_exists(home: &Path, session_id: &str) -> bool {
    let root = home.join(".codex").join("sessions");
    walk_for_session(&root, session_id, 4)
}

fn walk_for_session(dir: &Path, session_id: &str, depth: usize) -> bool {
    if depth == 0 {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if walk_for_session(&path, session_id, depth - 1) {
                return true;
            }
        } else if let Some(name) = path.file_name().and_then(|s| s.to_str())
            && name.starts_with("rollout-")
            && name.ends_with(".jsonl")
            && name.contains(session_id)
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agy_conversation_is_resumable_while_its_store_holds_it() {
        let home = tempfile::tempdir().unwrap();
        let id = "432e3230-0fe6-4203-8cbf-f9863b53e417";
        assert_eq!(
            session_jsonl_exists(&Tool::Agy, id, Some(home.path())),
            Some(false)
        );
        let store = home.path().join(".gemini/antigravity-cli/conversations");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join(format!("{id}.db")), b"").unwrap();
        assert_eq!(
            session_jsonl_exists(&Tool::Agy, id, Some(home.path())),
            Some(true)
        );
    }
}
