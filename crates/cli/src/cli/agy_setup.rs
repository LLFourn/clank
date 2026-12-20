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

/// clank's named hook as agy reads it. The Stop hands off and never parks,
/// so it takes the handoff's own ceiling.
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
        "Stop": handler(super::handoff_hook::RUNNER_TIMEOUT_SECS),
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

/// The rule in agy's settings that lets it run every `clank` command
/// without asking (agy 1.6.1, `agy_permission_prompt` in
/// docs/harness-support.toml): `command(<prefix>)` allows a command that
/// starts with the prefix, a multi-line argument included, and in Auto
/// mode it decides before agy's own safety review would ask. agy reads it
/// at launch, so an agent started before setup wrote it still asks. A
/// command that substitutes another (`` `…` ``, `$(…)`) is allowed only
/// by a rule naming it exactly, which no rule for `clank` is.
pub(super) const ALLOW_RULE: &str = "command(clank)";

/// agy's CLI settings, beside its customization root under `~/.gemini`.
pub(super) fn settings_path(provider_root: &Path) -> std::path::PathBuf {
    provider_root
        .parent()
        .unwrap_or(provider_root)
        .join("antigravity-cli/settings.json")
}

/// Whether `rule` is one of agy's command rules for `clank` or some
/// `clank` command.
fn names_clank(rule: &str) -> bool {
    rule.strip_prefix("command(")
        .and_then(|r| r.strip_suffix(')'))
        .is_some_and(|prefix| prefix == "clank" || prefix.starts_with("clank "))
}

/// The rules under `permissions.<list>` in agy's `settings`.
fn rules<'a>(settings: &'a Value, list: &str) -> impl Iterator<Item = &'a str> {
    settings
        .get("permissions")
        .and_then(|p| p.get(list))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

/// Whether agy's settings at `path` hold [`ALLOW_RULE`]. A `deny` or `ask`
/// rule the user wrote for `clank` is theirs to keep, so setup refuses
/// rather than allow what they restricted.
pub(super) fn rule_ready(path: &Path) -> anyhow::Result<bool> {
    let settings = read(path)?;
    for list in ["deny", "ask"] {
        if let Some(rule) = rules(&settings, list).find(|r| names_clank(r)) {
            anyhow::bail!(
                "{}: `permissions.{list}` holds `{rule}`; clank will not allow what it \
                 restricts. Remove it, or keep answering agy's prompts for clank commands",
                path.display()
            );
        }
    }
    Ok(rules(&settings, "allow").any(|r| r == ALLOW_RULE))
}

/// Add [`ALLOW_RULE`] to `permissions.allow` in agy's settings at `path`,
/// keeping every other setting and rule.
pub(super) fn install_rule(
    path: &Path,
    dry_run: bool,
    summary: &mut Vec<String>,
) -> anyhow::Result<()> {
    if rule_ready(path)? {
        summary.push(format!("  ok    {} (agy `{ALLOW_RULE}`)", path.display()));
        return Ok(());
    }
    let mut settings = read(path)?;
    let root = settings
        .as_object_mut()
        .with_context(|| format!("{} is not a JSON object", path.display()))?;
    let permissions = root
        .entry("permissions")
        .or_insert_with(|| Value::Object(Default::default()))
        .as_object_mut()
        .with_context(|| format!("{}: `permissions` is not an object", path.display()))?;
    permissions
        .entry("allow")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .with_context(|| format!("{}: `permissions.allow` is not a list", path.display()))?
        .push(Value::String(ALLOW_RULE.into()));
    if !dry_run {
        let serialized = serde_json::to_string_pretty(&settings)?;
        super::setup::publish_asset(path, format!("{serialized}\n").as_bytes())
            .with_context(|| format!("writing `{}`", path.display()))?;
    }
    summary.push(format!("  merge {} (agy `{ALLOW_RULE}`)", path.display()));
    Ok(())
}

#[cfg(test)]
#[path = "agy_setup_tests.rs"]
mod tests;
