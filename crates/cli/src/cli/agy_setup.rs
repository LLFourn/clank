//! agy's user-wide hooks. agy 1.5.25 loads `hooks.json` from its global
//! customization root, `~/.gemini/config/` (observed with a temporary
//! global file; the workspace's `.agents/hooks.json` loads beside it), and
//! merges every named hook in it. clank owns the one named
//! [`HOOK_NAME`] and writes it whole; every other name in the file is the
//! user's and is kept as it was.

use std::path::Path;

use anyhow::Context;
use serde_json::Value;

/// The named hook clank owns in agy's `hooks.json`.
pub(super) const HOOK_NAME: &str = "clank";

/// One command for both events: the payload names which one ran.
pub(super) const COMMAND: &str = "clank stop-hook --tool agy";

/// A SessionStart only binds and reports the start, well inside this.
const SESSION_START_TIMEOUT_SECS: u64 = 15;

/// clank's named hook as agy reads it. agy 1.5.25 held a Stop hook for 40s
/// under a `timeout` of 2147483 (observed), so the Stop takes the same
/// ceiling as the other harnesses' parked Stops.
pub(super) fn owned() -> Value {
    let handler = |timeout: u64| {
        serde_json::json!([{
            "type": "command",
            "command": COMMAND,
            "timeout": timeout,
        }])
    };
    serde_json::json!({
        "SessionStart": handler(SESSION_START_TIMEOUT_SECS),
        "Stop": handler(super::setup::HOOK_TIMEOUT_SECS),
    })
}

/// `hooks` with clank's named hook replaced by [`owned`], every other name
/// left as it was.
pub(super) fn merge(hooks: &mut Value, path: &Path) -> anyhow::Result<()> {
    hooks
        .as_object_mut()
        .with_context(|| format!("{} is not a JSON object", path.display()))?
        .insert(HOOK_NAME.into(), owned());
    Ok(())
}

fn read(path: &Path) -> anyhow::Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(content) => serde_json::from_str(&content)
            .with_context(|| format!("parsing `{}` as JSON", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::json!({})),
        Err(e) => Err(e).with_context(|| format!("reading `{}`", path.display())),
    }
}

/// Whether `path` already holds clank's named hook exactly.
pub(super) fn ready(path: &Path) -> anyhow::Result<bool> {
    let mut hooks = read(path)?;
    let before = hooks.clone();
    merge(&mut hooks, path)?;
    Ok(hooks == before)
}

pub(super) fn install_hooks(
    path: &Path,
    dry_run: bool,
    summary: &mut Vec<String>,
) -> anyhow::Result<()> {
    let mut hooks = read(path)?;
    let before = hooks.clone();
    merge(&mut hooks, path)?;
    if hooks == before {
        summary.push(format!(
            "  ok    {} (agy `{HOOK_NAME}` hook)",
            path.display()
        ));
        return Ok(());
    }
    if !dry_run {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating `{}`", parent.display()))?;
        }
        let serialized = serde_json::to_string_pretty(&hooks)?;
        super::setup::publish_asset(path, format!("{serialized}\n").as_bytes())
            .with_context(|| format!("writing `{}`", path.display()))?;
    }
    summary.push(format!(
        "  merge {} (agy `{HOOK_NAME}` hook)",
        path.display()
    ));
    Ok(())
}

#[cfg(test)]
#[path = "agy_setup_tests.rs"]
mod tests;
