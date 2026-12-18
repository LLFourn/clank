use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use clank_core::HookEvent;
use clank_core::agent_config::LaunchConfig;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Config {
    pub review: ReviewConfig,
    /// `Some(cmd)` = hook set, `None` = explicitly disabled (null).
    /// Absent keys are not in the map at all.
    pub hooks: BTreeMap<HookEvent, Option<String>>,
    /// `clank diff` settings — editor launch profile + default
    /// wait behavior. Layered field-by-field via `apply_layer`
    /// (matches `review`/`hooks`; NOT REPLACE like `agents`).
    pub diff: DiffConfig,
    /// `clank finish` settings.
    pub finish: FinishConfig,
    /// The monitor's recovery of agents nothing is waking.
    pub recovery: RecoveryConfig,
    /// The program `clank tui` opens a commit's file in, by lowercase
    /// extension without its dot (`md`, `rs`): an argv word list the
    /// file's path is appended to. Layered per extension.
    pub open: BTreeMap<String, Vec<String>>,
}

/// Recovery config, from `.clank/config.json#/recovery`. Each duration is
/// in seconds, and `None` is `off`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryConfig {
    /// Between blind nudges of an agent that owes work and whose record
    /// cannot be read.
    pub blind_nudge: Option<u64>,
    /// How long a running turn's record may stay silent before a warning.
    pub stall_warn: Option<u64>,
    /// How long after that warning the stalled agent is nudged.
    pub stall_nudge: Option<u64>,
}

impl Default for RecoveryConfig {
    fn default() -> Self {
        Self {
            blind_nudge: None,
            stall_warn: Some(40 * 60),
            stall_nudge: Some(5 * 60),
        }
    }
}

impl RecoveryConfig {
    pub(crate) fn stall(&self) -> Option<super::recovery::Stall> {
        Some(super::recovery::Stall {
            warn: self.stall_warn?,
            nudge: self.stall_nudge,
        })
    }

    fn field(&mut self, key: &str) -> Option<&mut Option<u64>> {
        match key {
            "recovery.blind_nudge" => Some(&mut self.blind_nudge),
            "recovery.stall_warn" => Some(&mut self.stall_warn),
            "recovery.stall_nudge" => Some(&mut self.stall_nudge),
            _ => None,
        }
    }
}

/// `off`, or a duration in clank's grammar; `0` is `off` too.
fn parse_blind_nudge(raw: &str) -> anyhow::Result<Option<u64>> {
    if raw.trim() == "off" {
        return Ok(None);
    }
    Ok(super::wait::parse_duration_str(raw)?.map(|d| d.as_secs()))
}

/// The shortest way to write `secs` back in the grammar it was read in.
pub(crate) fn show_duration(secs: u64) -> String {
    match secs {
        s if s % 3600 == 0 => format!("{}h", s / 3600),
        s if s % 60 == 0 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

/// `clank finish` config. Loaded from `.clank/config.json#/finish` (user +
/// repo scopes, repo shadows user).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FinishConfig {
    /// When true, `clank finish` collapses the plan into ONE commit using the
    /// finish message (as if `--squash <message>` were passed). `--no-squash`
    /// overrides per-finish; `--purge` / an explicit `--squash` are respected.
    pub autosquash: bool,
}

/// `clank diff` config: editor launch profile + default wait
/// behavior. Loaded from `.clank/config.json#/diff` (user and
/// repo scopes, layered field-by-field).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct DiffConfig {
    /// Editor launch profile. `None` means no editor is
    /// configured; `clank diff` errors with a message naming
    /// `diff.editor.command`. Default-empty avoids accidentally
    /// launching `$EDITOR` (which users may set for git commit
    /// message editing but not as their diff review surface).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<LaunchConfig>,
    /// Default `--wait` behavior. `Some(true)` = wait by default
    /// (`--no-wait` overrides). `Some(false)` = fire-and-forget
    /// (`--wait` overrides). `None` = fire-and-forget (system
    /// default per lloyd's wording: "otherwise it just opens and
    /// continues").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewConfig {
    pub adhoc_feedback: bool,
    pub plan_feedback: bool,
    pub require_commit_prefix: bool,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            adhoc_feedback: false,
            plan_feedback: true,
            require_commit_prefix: false,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct ConfigFile {
    #[serde(default)]
    review: Option<ReviewFile>,
    #[serde(default)]
    hooks: Option<HooksFile>,
    #[serde(default)]
    diff: Option<DiffFile>,
    #[serde(default)]
    finish: Option<FinishFile>,
    #[serde(default)]
    recovery: Option<RecoveryFile>,
    #[serde(default)]
    open: Option<BTreeMap<String, Vec<String>>>,
}

#[derive(Debug, Default, Deserialize)]
struct RecoveryFile {
    #[serde(default)]
    blind_nudge: Option<String>,
    #[serde(default)]
    stall_warn: Option<String>,
    #[serde(default)]
    stall_nudge: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct FinishFile {
    #[serde(default)]
    autosquash: Option<bool>,
}

/// Lossy-deserialize wrapper for `.clank/config.json#/diff`. Used
/// by `apply_layer`. Uses presence-aware Option fields on the
/// editor's sub-fields so field-by-field layering per OQ7 of
/// `clank-diff-editor` actually works — codex 8cccb87 caught
/// that replacing the whole LaunchConfig dropped user-scope
/// args/env when repo-scope set only command.
#[derive(Debug, Default, Deserialize)]
struct DiffFile {
    #[serde(default)]
    editor: Option<DiffEditorFile>,
    #[serde(default)]
    wait: Option<bool>,
}

/// Layer-specific editor file. Each field is `Option<T>` so we
/// can distinguish "absent from this layer" from "explicitly
/// empty." `apply_layer` merges field-by-field into
/// `cfg.diff.editor`.
#[derive(Debug, Default, Deserialize)]
struct DiffEditorFile {
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Option<Vec<String>>,
    #[serde(default)]
    env: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Default, Deserialize)]
struct ReviewFile {
    #[serde(default, alias = "force_review_on_misc_commits")]
    adhoc_feedback: Option<bool>,
    #[serde(default, alias = "force_review_on_plan_commits")]
    plan_feedback: Option<bool>,
    #[serde(default)]
    require_commit_prefix: Option<bool>,
}

#[derive(Debug, Default)]
struct HooksFile {
    entries: BTreeMap<String, serde_json::Value>,
}

impl<'de> Deserialize<'de> for HooksFile {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map: BTreeMap<String, serde_json::Value> = Deserialize::deserialize(deserializer)?;
        Ok(HooksFile { entries: map })
    }
}

impl HooksFile {
    fn get(&self, event: HookEvent) -> Option<Option<String>> {
        let key_underscore = event_to_key_name(event);
        let key_kebab = event.as_str();
        let val = self
            .entries
            .get(key_underscore)
            .or_else(|| self.entries.get(key_kebab))?;
        match val {
            serde_json::Value::Null => Some(None),
            serde_json::Value::String(s) => Some(Some(s.clone())),
            _ => None,
        }
    }
}

/// Round-trip typed schema for `<repo>/.clank/config.json`.
///
/// Carries the flat config sections (`review`, `hooks`, `diff`)
/// for `clank config` read-modify-write. NOTE: agent
/// registration moved out of this struct entirely
/// (`teams-based-agent-registration`); the `team` / `promoted`
/// fields live on `teams_config::RepoConfigFile` and any unknown
/// keys round-trip through the `extra` flatten below.
/// catchall preserves unknown top-level keys so a newer clank's
/// config keys don't get wiped by an older clank's `agent add`.
///
/// **NOTE**: the `apply_layer` path (the read-only loader used by
/// [`load`]) still uses its own private structs, which read only the
/// settings it layers. The two paths are NOT unified yet — see the
/// queued `typed-config-dogfood` plan.
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct RepoConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewSection>,
    /// Typed hook entries per `typed-config-dogfood`. Producers
    /// construct via `HooksSection` rather than `BTreeMap<String,
    /// Value>` so schema drift is a type error, not a silent
    /// round-trip drop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<HooksSection>,
    /// `clank diff` settings — editor launch profile + default
    /// wait behavior. Round-tripped so `clank config` set
    /// operations preserve it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<DiffConfig>,
    /// `clank finish` settings. Round-tripped so `clank config` set
    /// operations preserve it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish: Option<FinishSection>,
    /// Forward-compat catchall: any top-level key this version
    /// of clank doesn't know about. Preserved on round-trip.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct FinishSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autosquash: Option<bool>,
}

/// Typed `hooks` section for round-trip producers per
/// `typed-config-dogfood`. Each entry is `Option<Option<String>>`
/// so presence-aware semantics work:
/// - `Some(Some("cmd"))` = explicitly set
/// - `Some(None)` = explicitly null (disable)
/// - `None` = absent (use default)
///
/// The `extra` flatten catchall preserves unknown hook event
/// names on round-trip — ruthless caught the gap on b6323be
/// (`RepoConfigFile.extra` catches unknown SECTIONS at the top
/// level, NOT unknown FIELDS inside hooks; without per-section
/// `extra`, round-trip would silently drop forward-compat
/// hooks).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct HooksSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<Option<String>>,
    /// Forward-compat catchall for hook event names this build
    /// doesn't know about yet. `serde_json::Value` (NOT
    /// `Option<String>`) so a newer clank can write a richer
    /// hook value shape (e.g. `{"future_hook": {"cmd": "x",
    /// "env": {...}}}`) and an older clank's read-modify-write
    /// preserves it intact. Codex caught the regression on
    /// 2706484: narrowing to `Option<String>` would have made
    /// `RepoConfigFile` parsing REJECT any non-string/non-null
    /// unknown hook value — breaking the forward-compat the
    /// typed round-trip is supposed to provide. The lossy
    /// `HooksFile` reader (used by `apply_layer`) already
    /// returns `None` for non-string lookups, so the typed
    /// `Config.hooks` semantic doesn't change.
    #[serde(flatten, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Round-trip variant of [`ReviewFile`] (which is Deserialize-only).
/// Same field names + serde aliases so a config written by the
/// round-trip path stays readable by the `apply_layer` path.
///
/// Legacy aliases `force_review_on_misc_commits` /
/// `force_review_on_plan_commits` are accepted on deserialize
/// (matching [`ReviewFile`]) and **canonicalized** on
/// reserialize (output always uses the modern names). Codex
/// caught the missing aliases on 9218aa9 — without them, a
/// config using the legacy keys would lose its review settings
/// after any agent-mutation round-trip.
/// The remote's remembered facts for this repo: the port it listens
/// on, sampled from the OS the first time and kept so the URL is the
/// same next time (a-repo-remembers-its-port).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WebSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Attach this repo to a separately started host instead of
    /// launching the default local Cloudflare host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach: Option<WebAttach>,
}

/// Connector credentials stay in the gitignored repo config. The
/// browser URL belongs to the host's own login policy.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WebAttach {
    pub endpoint: String,
    pub session: String,
    pub credential: String,
    pub browser_url: String,
}

impl WebAttach {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.session.is_empty() && self.session.len() <= 128,
            "web.attach.session must contain 1–128 bytes"
        );
        anyhow::ensure!(
            !self.credential.is_empty(),
            "web.attach.credential is empty"
        );
        let endpoint = url::Url::parse(&self.endpoint)?;
        let browser = url::Url::parse(&self.browser_url)?;
        let safe = |url: &url::Url, secure: &str, local: &str| {
            let loopback = url.host_str().is_some_and(|host| {
                host.eq_ignore_ascii_case("localhost")
                    || host
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|address| address.is_loopback())
            });
            (url.scheme() == secure || (url.scheme() == local && loopback))
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        };
        anyhow::ensure!(
            safe(&endpoint, "wss", "ws"),
            "web.attach.endpoint must use wss, or ws on loopback"
        );
        anyhow::ensure!(
            safe(&browser, "https", "http"),
            "web.attach.browser_url must use https, or http on loopback"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ReviewSection {
    #[serde(
        default,
        alias = "force_review_on_misc_commits",
        skip_serializing_if = "Option::is_none"
    )]
    pub adhoc_feedback: Option<bool>,
    #[serde(
        default,
        alias = "force_review_on_plan_commits",
        skip_serializing_if = "Option::is_none"
    )]
    pub plan_feedback: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_commit_prefix: Option<bool>,
}

/// The effective config: the defaults, then the user's layer, then the
/// repo's. A layer this build cannot read is an error, never skipped:
/// skipping it would apply the wrong settings without saying so.
pub fn load(repo_root: &Path) -> anyhow::Result<Config> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    #[cfg(test)]
    let home = without_user_layer::home_for(repo_root, home);
    load_with_home(repo_root, home.as_deref())
}

/// Test repos whose [`load`] reads no user layer: the monitor serves a
/// wait in the test's own thread pool, which no test can give a `HOME`
/// of its own, so the developer's `~/.clank/config.json` would decide it.
#[cfg(test)]
pub(crate) mod without_user_layer {
    use std::path::{Path, PathBuf};

    static REPOS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

    /// [`super::load`] of `repo` reads no user layer from now on.
    pub(crate) fn for_repo(repo: &Path) {
        let repo = dunce::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
        REPOS.lock().unwrap().push(repo);
    }

    pub(super) fn home_for(repo: &Path, home: Option<PathBuf>) -> Option<PathBuf> {
        let repo = dunce::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
        match REPOS.lock().unwrap().contains(&repo) {
            true => None,
            false => home,
        }
    }
}

/// Home-explicit [`load`] — for in-process callers (query cores,
/// tests) that supply the home dir rather than reading `$HOME`.
/// Plan: dogfood-init-setup-in-tests (Phase B).
pub fn load_with_home(repo_root: &Path, home: Option<&Path>) -> anyhow::Result<Config> {
    let mut cfg = Config::default();
    apply_layer(&mut cfg, user_layer(home)?)?;
    apply_layer(&mut cfg, repo_layer(repo_root)?)?;
    Ok(cfg)
}

/// A config layer as its owner read it, and the file it came from.
struct Layer {
    path: PathBuf,
    doc: serde_json::Map<String, serde_json::Value>,
}

fn user_layer(home: Option<&Path>) -> anyhow::Result<Option<Layer>> {
    let Some(home) = home else { return Ok(None) };
    Ok(Some(Layer {
        path: clank_user_config::path(home),
        doc: clank_user_config::read(home)?,
    }))
}

fn repo_layer(repo_root: &Path) -> anyhow::Result<Option<Layer>> {
    Ok(
        crate::agent_store::repo_config::read_document(repo_root)?.map(|doc| Layer {
            path: crate::agent_store::repo_config::path(repo_root),
            doc,
        }),
    )
}

/// Whether `doc` holds every setting this build layers in a form it
/// reads: the check a config's owner makes before it admits an edit, so
/// a setting the loader would refuse is never written beside a new one.
pub(crate) fn check_layer(
    path: &Path,
    doc: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), clank_user_config::versioned::Refusal> {
    apply_layer(
        &mut Config::default(),
        Some(Layer {
            path: path.to_path_buf(),
            doc: doc.clone(),
        }),
    )
    .map(|_| ())
}

fn apply_layer(
    cfg: &mut Config,
    layer: Option<Layer>,
) -> Result<BTreeSet<String>, clank_user_config::versioned::Refusal> {
    let mut present: BTreeSet<String> = BTreeSet::new();
    let Some(Layer { path, doc }) = layer else {
        return Ok(present);
    };
    let parsed: ConfigFile = serde_json::from_value(serde_json::Value::Object(doc))
        .map_err(|e| clank_user_config::versioned::Refusal::malformed(&path, e))?;
    if let Some(review) = parsed.review {
        if let Some(v) = review.adhoc_feedback {
            cfg.review.adhoc_feedback = v;
            present.insert("review.adhoc_feedback".to_string());
        }
        if let Some(v) = review.plan_feedback {
            cfg.review.plan_feedback = v;
            present.insert("review.plan_feedback".to_string());
        }
        if let Some(v) = review.require_commit_prefix {
            cfg.review.require_commit_prefix = v;
            present.insert("review.require_commit_prefix".to_string());
        }
    }
    if let Some(hooks) = parsed.hooks
        && let Some(v) = hooks.get(HookEvent::Blocked)
    {
        cfg.hooks.insert(HookEvent::Blocked, v);
        present.insert(format!("hooks.{}", event_to_key_name(HookEvent::Blocked)));
    }
    // Field-by-field diff layering: per OQ7 (clank-diff-editor),
    // repo-scope overrides user-scope at the field level. If
    // repo-scope sets diff.wait but not diff.editor, the editor
    // stays from user-scope. Each non-None field replaces the
    // current effective value.
    if let Some(diff) = parsed.diff {
        if let Some(editor_layer) = diff.editor {
            // Field-by-field merge per OQ7. Start from the
            // current effective editor (Some/None) and overlay
            // any fields the new layer explicitly sets. Codex
            // 8cccb87 caught the whole-struct replacement bug
            // that dropped user-scope args/env when repo-scope
            // set only command.
            let mut effective = cfg.diff.editor.clone().unwrap_or_default();
            if let Some(cmd) = editor_layer.command {
                effective.command = Some(cmd);
                present.insert("diff.editor.command".to_string());
            }
            if let Some(args) = editor_layer.args {
                effective.args = args;
            }
            if let Some(env) = editor_layer.env {
                effective.env = env;
            }
            cfg.diff.editor = Some(effective);
        }
        if let Some(wait) = diff.wait {
            cfg.diff.wait = Some(wait);
            present.insert("diff.wait".to_string());
        }
    }
    if let Some(finish) = parsed.finish
        && let Some(v) = finish.autosquash
    {
        cfg.finish.autosquash = v;
        present.insert("finish.autosquash".to_string());
    }
    for (ext, argv) in parsed.open.unwrap_or_default() {
        if argv.first().is_none_or(|program| program.is_empty()) {
            return Err(clank_user_config::versioned::Refusal::malformed(
                &path,
                format!("open.{ext}: names no program"),
            ));
        }
        let key = ext.trim_start_matches('.').to_ascii_lowercase();
        present.insert(format!("open.{key}"));
        cfg.open.insert(key, argv);
    }
    let recovery = parsed.recovery.unwrap_or_default();
    for (key, raw) in [
        ("recovery.blind_nudge", recovery.blind_nudge),
        ("recovery.stall_warn", recovery.stall_warn),
        ("recovery.stall_nudge", recovery.stall_nudge),
    ] {
        let Some(raw) = raw else { continue };
        let v = parse_blind_nudge(&raw).map_err(|e| {
            clank_user_config::versioned::Refusal::malformed(&path, format!("{key}: {e}"))
        })?;
        *cfg.recovery.field(key).expect("a recovery key") = v;
        present.insert(key.to_string());
    }
    Ok(present)
}

// ── Key catalog ──────────────────────────────────────────────────────────────

pub struct KeyDef {
    pub section: &'static str,
    pub name: &'static str,
    pub type_desc: &'static str,
    pub default: &'static str,
    pub help: &'static str,
}

pub static KEY_CATALOG: &[KeyDef] = &[
    KeyDef {
        section: "review",
        name: "adhoc_feedback",
        type_desc: "bool",
        default: "false",
        help: "Require review for ad-hoc (non-plan) commits",
    },
    KeyDef {
        section: "review",
        name: "plan_feedback",
        type_desc: "bool",
        default: "true",
        help: "Require review for plan-attributed commits",
    },
    KeyDef {
        section: "review",
        name: "require_commit_prefix",
        type_desc: "bool",
        default: "false",
        help: "Require [plan] or [misc] commit title prefixes",
    },
    KeyDef {
        section: "hooks",
        name: "blocked",
        type_desc: "string|null",
        default: "null",
        help: "Shell command to run when an agent creates a block",
    },
    KeyDef {
        section: "diff",
        name: "editor.command",
        type_desc: "string|null",
        default: "null",
        help: "Editor executable for `clank diff`. Args/env need hand-editing in .clank/config.json under diff.editor.{args,env}",
    },
    KeyDef {
        section: "diff",
        name: "wait",
        type_desc: "bool",
        default: "false",
        help: "Default `--wait` behavior for `clank diff`; --no-wait/--wait override",
    },
    KeyDef {
        section: "finish",
        name: "autosquash",
        type_desc: "bool",
        default: "false",
        help: "Collapse a plan into one commit at `clank finish` by REWRITING the current branch in place (rewrites published history if the branch was already pushed); `--no-squash` skips it for one finish",
    },
    KeyDef {
        section: "recovery",
        name: "blind_nudge",
        type_desc: "duration|off",
        default: "off",
        help: "Nudge an agent that owes work and whose record clank cannot read, at most once per stuck interval, checking again at this interval (doubling, up to 4h) while there is nowhere to send it; `off` leaves such an agent to a person",
    },
    KeyDef {
        section: "recovery",
        name: "stall_warn",
        type_desc: "duration|off",
        default: "40m",
        help: "Warn when an agent that owes work has a running turn whose record has been silent this long; `off` disables the stall watchdog",
    },
    KeyDef {
        section: "recovery",
        name: "stall_nudge",
        type_desc: "duration|off",
        default: "5m",
        help: "Nudge a stalled agent this long after its warning, once per quiet period (the nudge may stop a tool that is still running); `off` warns and never nudges",
    },
];

// ── Source tracking ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ValueSource {
    Default,
    User,
    Repo,
}

impl std::fmt::Display for ValueSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ValueSource::Default => f.write_str("default"),
            ValueSource::User => f.write_str("user"),
            ValueSource::Repo => f.write_str("repo"),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct KeyValue {
    pub key: String,
    pub value: String,
    pub source: ValueSource,
    pub description: &'static str,
}

pub fn resolve_key_values(repo_root: &Path) -> anyhow::Result<Vec<KeyValue>> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    resolve_key_values_with_home(repo_root, home.as_deref())
}

fn resolve_key_values_with_home(
    repo_root: &Path,
    home: Option<&Path>,
) -> anyhow::Result<Vec<KeyValue>> {
    let mut sources: BTreeMap<String, ValueSource> = BTreeMap::new();

    let mut user_cfg = Config::default();
    let user_present = apply_layer(&mut user_cfg, user_layer(home)?)?;

    let mut repo_cfg = user_cfg.clone();
    let repo_present = apply_layer(&mut repo_cfg, repo_layer(repo_root)?)?;

    for key in &repo_present {
        sources.insert(key.clone(), ValueSource::Repo);
    }
    for key in &user_present {
        sources.entry(key.clone()).or_insert(ValueSource::User);
    }

    Ok(KEY_CATALOG
        .iter()
        .map(|def| {
            let key = format!("{}.{}", def.section, def.name);
            let value = get_value(&repo_cfg, &key);
            let source = sources.get(&key).copied().unwrap_or(ValueSource::Default);
            KeyValue {
                key,
                value,
                source,
                description: def.help,
            }
        })
        .collect())
}

fn hook_display(v: Option<&Option<String>>) -> String {
    match v {
        Some(Some(cmd)) => cmd.clone(),
        _ => "null".to_string(),
    }
}

pub fn get_value(cfg: &Config, key: &str) -> String {
    match key {
        "review.adhoc_feedback" => cfg.review.adhoc_feedback.to_string(),
        "review.plan_feedback" => cfg.review.plan_feedback.to_string(),
        "review.require_commit_prefix" => cfg.review.require_commit_prefix.to_string(),
        "hooks.blocked" => hook_display(cfg.hooks.get(&HookEvent::Blocked)),
        "diff.editor.command" => cfg
            .diff
            .editor
            .as_ref()
            .and_then(|l| l.command.clone())
            .unwrap_or_else(|| "null".to_string()),
        "diff.wait" => cfg
            .diff
            .wait
            // Catalog default is "false"; report the effective
            // default (NOT "null") when unset so `clank config`
            // matches what `clank diff` actually uses (codex
            // d861e85 caught the catalog/get-value mismatch).
            .unwrap_or(false)
            .to_string(),
        "finish.autosquash" => cfg.finish.autosquash.to_string(),
        "recovery.blind_nudge" | "recovery.stall_warn" | "recovery.stall_nudge" => cfg
            .recovery
            .clone()
            .field(key)
            .and_then(|v| *v)
            .map_or_else(|| "off".to_string(), show_duration),
        _ => "unknown key".to_string(),
    }
}

fn event_to_key_name(event: HookEvent) -> &'static str {
    match event {
        HookEvent::Blocked => "blocked",
    }
}

/// Map a dotted catalog key to its JSON path. Slice depth varies:
/// most keys are two-level (`review.adhoc_feedback` → `["review",
/// "adhoc_feedback"]`); `diff.editor.command` is three-level
/// (`["diff", "editor", "command"]`).
fn key_to_json_path(key: &str) -> Option<&'static [&'static str]> {
    match key {
        "review.adhoc_feedback" => Some(&["review", "adhoc_feedback"]),
        "review.plan_feedback" => Some(&["review", "plan_feedback"]),
        "review.require_commit_prefix" => Some(&["review", "require_commit_prefix"]),
        "hooks.blocked" => Some(&["hooks", "blocked"]),
        "diff.wait" => Some(&["diff", "wait"]),
        "diff.editor.command" => Some(&["diff", "editor", "command"]),
        "finish.autosquash" => Some(&["finish", "autosquash"]),
        "recovery.blind_nudge" => Some(&["recovery", "blind_nudge"]),
        "recovery.stall_warn" => Some(&["recovery", "stall_warn"]),
        "recovery.stall_nudge" => Some(&["recovery", "stall_nudge"]),
        _ => None,
    }
}

// ── run() ─────────────────────────────────────────────────────────────────────

use super::{ConfigArgs, ConfigKey, ConfigKeyArgs};

/// `clank config --json` (no subcommand) wire shape — the effective
/// merged config. Borrows from a [`Config`]; each hook is the
/// effective command or `null` (both "absent" and "explicitly
/// disabled" render `null`, matching the prior `Option<&Option<_>>`
/// serialization). typed-json-not-json-macro.
#[derive(serde::Serialize)]
struct ConfigJson<'a> {
    review: ReviewJson,
    hooks: HooksJson<'a>,
    diff: DiffJson<'a>,
    finish: FinishJson,
    recovery: RecoveryJson,
}

#[derive(serde::Serialize)]
struct FinishJson {
    autosquash: bool,
}

/// Seconds, or `null` for `off`.
#[derive(serde::Serialize)]
struct RecoveryJson {
    blind_nudge: Option<u64>,
    stall_warn: Option<u64>,
    stall_nudge: Option<u64>,
}

#[derive(serde::Serialize)]
struct ReviewJson {
    adhoc_feedback: bool,
    plan_feedback: bool,
    require_commit_prefix: bool,
}

#[derive(serde::Serialize)]
struct HooksJson<'a> {
    blocked: Option<&'a str>,
}

#[derive(serde::Serialize)]
struct DiffJson<'a> {
    editor: Option<&'a LaunchConfig>,
    wait: Option<bool>,
}

impl<'a> From<&'a Config> for ConfigJson<'a> {
    fn from(cfg: &'a Config) -> Self {
        // The prior `json!` serialized `cfg.hooks.get(..)` =
        // `Option<&Option<String>>`: a missing key OR an explicit
        // null both rendered `null`; a set command rendered the
        // string. Flatten both layers to `Option<&str>`.
        let hook = |event| cfg.hooks.get(&event).and_then(|v| v.as_deref());
        Self {
            review: ReviewJson {
                adhoc_feedback: cfg.review.adhoc_feedback,
                plan_feedback: cfg.review.plan_feedback,
                require_commit_prefix: cfg.review.require_commit_prefix,
            },
            hooks: HooksJson {
                blocked: hook(HookEvent::Blocked),
            },
            diff: DiffJson {
                editor: cfg.diff.editor.as_ref(),
                wait: cfg.diff.wait,
            },
            finish: FinishJson {
                autosquash: cfg.finish.autosquash,
            },
            recovery: RecoveryJson {
                blind_nudge: cfg.recovery.blind_nudge,
                stall_warn: cfg.recovery.stall_warn,
                stall_nudge: cfg.recovery.stall_nudge,
            },
        }
    }
}

fn key_name(cmd: &ConfigKey) -> &'static str {
    match cmd {
        ConfigKey::ReviewAdhocFeedback(_) => "review.adhoc_feedback",
        ConfigKey::ReviewPlanFeedback(_) => "review.plan_feedback",
        ConfigKey::ReviewRequireCommitPrefix(_) => "review.require_commit_prefix",
        ConfigKey::HooksBlocked(_) => "hooks.blocked",
        ConfigKey::DiffEditorCommand(_) => "diff.editor.command",
        ConfigKey::DiffWait(_) => "diff.wait",
        ConfigKey::FinishAutosquash(_) => "finish.autosquash",
        ConfigKey::RecoveryBlindNudge(_) => "recovery.blind_nudge",
        ConfigKey::RecoveryStallWarn(_) => "recovery.stall_warn",
        ConfigKey::RecoveryStallNudge(_) => "recovery.stall_nudge",
    }
}

pub(crate) fn key_args(cmd: &ConfigKey) -> &ConfigKeyArgs {
    match cmd {
        ConfigKey::ReviewAdhocFeedback(a)
        | ConfigKey::ReviewPlanFeedback(a)
        | ConfigKey::ReviewRequireCommitPrefix(a)
        | ConfigKey::HooksBlocked(a)
        | ConfigKey::DiffEditorCommand(a)
        | ConfigKey::DiffWait(a)
        | ConfigKey::FinishAutosquash(a)
        | ConfigKey::RecoveryBlindNudge(a)
        | ConfigKey::RecoveryStallWarn(a)
        | ConfigKey::RecoveryStallNudge(a) => a,
    }
}

pub async fn run(args: ConfigArgs) -> anyhow::Result<()> {
    let repo = match &args.repo {
        Some(p) => dunce::canonicalize(p)?,
        None => {
            let cwd = std::env::current_dir()?;
            match crate::git_io::discover_work_dir(&cwd)? {
                Some(root) => dunce::canonicalize(&root)?,
                None => cwd,
            }
        }
    };

    let Some(cmd) = &args.command else {
        if args.json {
            let cfg = load(&repo)?;
            let obj = ConfigJson::from(&cfg);
            println!("{}", serde_json::to_string_pretty(&obj)?);
        } else {
            let kvs = resolve_key_values(&repo)?;
            let key_w = kvs.iter().map(|kv| kv.key.len()).max().unwrap_or(0);
            let val_w = kvs.iter().map(|kv| kv.value.len()).max().unwrap_or(0);
            for kv in &kvs {
                println!(
                    "{:<kw$}  {:<vw$}  ({})  {}",
                    kv.key,
                    kv.value,
                    kv.source,
                    kv.description,
                    kw = key_w,
                    vw = val_w,
                );
            }
        }
        return Ok(());
    };

    let key = key_name(cmd);
    let kargs = key_args(cmd);
    let def = KEY_CATALOG
        .iter()
        .find(|d| format!("{}.{}", d.section, d.name) == key)
        .expect("key_name always returns a catalog key");

    match kargs.value.as_deref() {
        None => {
            let kvs = resolve_key_values(&repo)?;
            let kv = kvs.iter().find(|kv| kv.key == key);
            println!("key:     {}.{}", def.section, def.name);
            println!("type:    {}", def.type_desc);
            println!("default: {}", def.default);
            if let Some(kv) = kv {
                println!("value:   {}", kv.value);
                println!("source:  {}", kv.source);
            }
            println!("help:    {}", def.help);
        }
        Some(value) => {
            if def.type_desc == "bool" && value != "true" && value != "false" {
                anyhow::bail!("{key} is a bool; value must be true or false");
            }
            if def.type_desc == "duration|off" {
                parse_blind_nudge(value).map_err(|e| anyhow::anyhow!("{key}: {e}, or off"))?;
            }
            let path = key_to_json_path(key).expect("key_name always returns a catalog key");
            // `--global` writes the user-scope config; otherwise the repo's.
            // Reads below still show the effective merged value (repo shadows
            // user), so the reported `source` reflects where it landed.
            if args.global {
                let home = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .ok_or_else(|| anyhow::anyhow!("--global needs $HOME set"))?;
                set_user_key(&home, path, value, def.type_desc)?;
            } else {
                crate::cli::init::support_before_first_config(&repo)?;
                set_repo_key(&repo, path, value, def.type_desc)?;
            }
            let kvs = resolve_key_values(&repo)?;
            if let Some(kv) = kvs.iter().find(|kv| kv.key == key) {
                println!("{} = {} ({})", kv.key, kv.value, kv.source);
            }
        }
    }

    Ok(())
}

/// Set a single key in the repo's `.clank/config.json`, creating it if
/// absent, inside the one repo-config transaction. Preserves unknown
/// keys.
pub(crate) fn set_repo_key(
    repo: &Path,
    path: &[&str],
    value: &str,
    type_desc: &str,
) -> anyhow::Result<()> {
    crate::agent_store::repo_config::transact_document(repo, |doc| {
        set_in(doc, path, value, type_desc)
    })
}

/// Set a single key in the user-scope `~/.clank/config.json`, inside the
/// one user-config transaction.
pub(crate) fn set_user_key(
    home: &Path,
    path: &[&str],
    value: &str,
    type_desc: &str,
) -> anyhow::Result<()> {
    crate::cli::team::transact_user_config(home, |doc| set_in(doc, path, value, type_desc))
}

/// Set `path` in `doc` to `value` read as `type_desc`, creating
/// intermediate objects.
fn set_in(
    doc: &mut serde_json::Map<String, serde_json::Value>,
    path: &[&str],
    value: &str,
    type_desc: &str,
) -> anyhow::Result<()> {
    if path.is_empty() {
        anyhow::bail!("empty JSON path");
    }
    let json_val = match type_desc {
        "bool" => match value {
            "true" => serde_json::Value::Bool(true),
            "false" => serde_json::Value::Bool(false),
            _ => anyhow::bail!("bool key requires true or false"),
        },
        _ => {
            if value == "null" {
                serde_json::Value::Null
            } else {
                serde_json::Value::String(value.to_string())
            }
        }
    };

    let mut cursor = doc;
    for segment in &path[..path.len() - 1] {
        let entry = cursor
            .entry(*segment)
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        cursor = entry
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("config segment `{segment}` is not an object"))?;
    }
    cursor.insert(path.last().unwrap().to_string(), json_val);
    Ok(())
}

/// True if `path` is PRESENT in the user-scope config (any value,
/// including `false`). A missing file counts as absent; one this build
/// cannot read is an error.
pub(crate) fn user_key_present(home: &Path, path: &[&str]) -> anyhow::Result<bool> {
    Ok(present_in(&clank_user_config::read(home)?, path))
}

fn present_in(doc: &serde_json::Map<String, serde_json::Value>, path: &[&str]) -> bool {
    let Some((first, rest)) = path.split_first() else {
        return true;
    };
    let mut cur = match doc.get(*first) {
        Some(v) => v,
        None => return false,
    };
    for seg in rest {
        match cur.get(seg) {
            Some(v) => cur = v,
            None => return false,
        }
    }
    true
}

/// Set `path` in the user-scope config to `value` ONLY IF absent (an
/// explicit value — even `false` — is preserved), the test and the write in
/// one user-config transaction. Returns whether it wrote. Used by `clank
/// setup` to seed a first-run default without clobbering a user's choice.
pub(crate) fn set_user_key_if_absent(
    home: &Path,
    path: &[&str],
    value: &str,
    type_desc: &str,
) -> anyhow::Result<bool> {
    crate::cli::team::transact_user_config(home, |doc| {
        if present_in(doc, path) {
            return Ok(false);
        }
        set_in(doc, path, value, type_desc)?;
        Ok(true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_web_host_requires_encrypted_remote_urls() {
        let mut attach = WebAttach {
            endpoint: "wss://host.example/connector".into(),
            session: "team".into(),
            credential: "connector-secret".into(),
            browser_url: "https://host.example/team".into(),
        };
        attach.validate().unwrap();
        attach.endpoint = "ws://host.example/connector".into();
        assert!(attach.validate().is_err());
        attach.endpoint = "ws://127.0.0.1:1234/connector".into();
        attach.browser_url = "http://localhost:1234/team".into();
        attach.validate().unwrap();
        attach.browser_url = "http://host.example/team".into();
        assert!(attach.validate().is_err());
    }

    #[test]
    fn recording_the_local_port_keeps_an_existing_host_attachment() {
        let repo = tempfile::tempdir().unwrap();
        let path = repo.path().join(".clank/config.json");
        write(
            &path,
            r#"{"web":{"attach":{"endpoint":"wss://host.example/connector","session":"team","credential":"secret","browser_url":"https://host.example/team"}}}"#,
        );
        crate::agent_store::record_web_port(repo.path(), 1234).unwrap();
        let web = crate::agent_store::load_repo_config_required(repo.path())
            .unwrap()
            .web
            .unwrap();
        assert_eq!(web.port, Some(1234));
        assert_eq!(web.attach.unwrap().session, "team");
    }

    fn write(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    fn load_isolated(repo: &Path) -> Config {
        load_with_home(repo, None).unwrap()
    }

    #[test]
    fn defaults_when_no_files() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = load_isolated(tmp.path());
        assert!(!cfg.review.adhoc_feedback);
        assert!(cfg.review.plan_feedback);
        assert!(!cfg.review.require_commit_prefix);
        assert!(cfg.hooks.is_empty());
    }

    #[test]
    fn key_catalog_defaults_match_review_config_default() {
        let defaults = ReviewConfig::default();
        let by_name = |name: &str| {
            KEY_CATALOG
                .iter()
                .find(|k| k.section == "review" && k.name == name)
                .unwrap_or_else(|| panic!("KEY_CATALOG missing review.{name}"))
        };
        assert_eq!(
            by_name("adhoc_feedback").default,
            defaults.adhoc_feedback.to_string()
        );
        assert_eq!(
            by_name("plan_feedback").default,
            defaults.plan_feedback.to_string()
        );
        assert_eq!(
            by_name("require_commit_prefix").default,
            defaults.require_commit_prefix.to_string()
        );
    }

    #[test]
    fn repo_layer_overrides_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_cfg = tmp.path().join(".clank/config.json");
        write(&repo_cfg, r#"{"review": {"adhoc_feedback": false}}"#);
        let cfg = load_isolated(tmp.path());
        assert!(!cfg.review.adhoc_feedback);
        assert!(cfg.review.plan_feedback);
    }

    #[test]
    fn legacy_key_name_accepted() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_cfg = tmp.path().join(".clank/config.json");
        write(
            &repo_cfg,
            r#"{"review": {"force_review_on_misc_commits": false}}"#,
        );
        let cfg = load_isolated(tmp.path());
        assert!(!cfg.review.adhoc_feedback);
    }

    #[test]
    fn a_layer_it_cannot_read_is_an_error_naming_the_file() {
        let repo = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let repo_cfg = repo.path().join(".clank/config.json");
        write(&repo_cfg, "not valid json");
        let err = format!("{:#}", load_with_home(repo.path(), None).unwrap_err());
        assert!(err.contains(&repo_cfg.display().to_string()), "{err}");
        assert!(resolve_key_values_with_home(repo.path(), None).is_err());

        std::fs::remove_file(&repo_cfg).unwrap();
        let user_cfg = clank_user_config::path(home.path());
        write(
            &user_cfg,
            r#"{"version": 2, "finish": {"autosquash": true}}"#,
        );
        let err = format!(
            "{:#}",
            load_with_home(repo.path(), Some(home.path())).unwrap_err()
        );
        assert!(
            err.contains(&user_cfg.display().to_string()) && err.contains("newer clank"),
            "{err}"
        );
    }

    #[test]
    fn hooks_in_config_json() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_cfg = tmp.path().join(".clank/config.json");
        write(
            &repo_cfg,
            r#"{"hooks": {"blocked": "notify block", "master_work": "retired"}}"#,
        );
        let cfg = load_isolated(tmp.path());
        assert_eq!(
            cfg.hooks[&HookEvent::Blocked],
            Some("notify block".to_string())
        );
        assert_eq!(cfg.hooks.len(), 1, "retired wait hooks are ignored");
    }

    #[test]
    fn blocked_hook_loads_from_config_json() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_cfg = tmp.path().join(".clank/config.json");
        write(&repo_cfg, r#"{"hooks": {"blocked": "block-cmd"}}"#);
        let cfg = load_isolated(tmp.path());
        assert_eq!(
            cfg.hooks[&HookEvent::Blocked],
            Some("block-cmd".to_string())
        );
    }

    #[test]
    fn set_repo_key_creates_file() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".clank")).unwrap();
        set_repo_key(tmp.path(), &["review", "adhoc_feedback"], "false", "bool").unwrap();
        let cfg = load_isolated(tmp.path());
        assert!(!cfg.review.adhoc_feedback);
    }

    #[test]
    fn get_value_returns_null_string_for_unset_hook() {
        let cfg = Config::default();
        assert_eq!(get_value(&cfg, "hooks.blocked"), "null");
    }

    #[test]
    fn set_bool_key_with_non_bool_value_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let args = super::super::ConfigArgs {
            command: Some(super::super::ConfigKey::ReviewAdhocFeedback(
                super::super::ConfigKeyArgs {
                    value: Some("banana".to_string()),
                },
            )),
            repo: Some(tmp.path().to_path_buf()),
            json: false,
            global: false,
        };
        let result = tokio::runtime::Runtime::new().unwrap().block_on(run(args));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("bool"));
    }

    #[test]
    fn a_first_repo_config_write_sets_up_what_init_would() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(tmp.path())
                .args(["init", "--quiet"])
                .status()
                .unwrap()
                .success()
        );
        let args = super::super::ConfigArgs {
            command: Some(super::super::ConfigKey::ReviewAdhocFeedback(
                super::super::ConfigKeyArgs {
                    value: Some("false".to_string()),
                },
            )),
            repo: Some(tmp.path().to_path_buf()),
            json: false,
            global: false,
        };
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(run(args))
            .unwrap();
        assert_eq!(
            crate::init_facts::classify_clank_gitignore(tmp.path()),
            crate::init_facts::GitignoreState::Canonical
        );
        assert_eq!(
            crate::git_io::post_rewrite_slot(tmp.path()).unwrap().state,
            crate::post_rewrite::SlotState::Clank { current: true }
        );
        assert!(tmp.path().join(".clank/config.json").is_file());
    }

    #[test]
    fn set_prints_new_effective_value() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".clank")).unwrap();
        set_repo_key(tmp.path(), &["review", "adhoc_feedback"], "false", "bool").unwrap();
        let kvs = resolve_key_values_with_home(tmp.path(), None).unwrap();
        let kv = kvs
            .iter()
            .find(|kv| kv.key == "review.adhoc_feedback")
            .unwrap();
        assert_eq!(kv.value, "false");
        assert_eq!(kv.source, ValueSource::Repo);
    }

    #[test]
    fn key_only_shows_value_and_source() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join(".clank/config.json"),
            r#"{"review": {"adhoc_feedback": false}}"#,
        );
        let kvs = resolve_key_values_with_home(tmp.path(), None).unwrap();
        let kv = kvs
            .iter()
            .find(|kv| kv.key == "review.adhoc_feedback")
            .unwrap();
        assert_eq!(kv.value, "false");
        assert_eq!(kv.source, ValueSource::Repo);
    }

    #[test]
    fn hook_set_true_writes_string_not_bool() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".clank")).unwrap();
        set_repo_key(tmp.path(), &["hooks", "blocked"], "true", "string|null").unwrap();
        let body = std::fs::read_to_string(tmp.path().join(".clank/config.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            v["hooks"]["blocked"],
            serde_json::Value::String("true".into())
        );
    }

    #[test]
    fn hook_set_null_writes_json_null() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".clank")).unwrap();
        set_repo_key(tmp.path(), &["hooks", "blocked"], "null", "string|null").unwrap();
        let body = std::fs::read_to_string(tmp.path().join(".clank/config.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(v["hooks"]["blocked"].is_null());
    }

    #[test]
    fn diff_config_defaults_when_section_absent() {
        // Test 2: .clank/config.json with no `diff` key → cfg.diff
        // is default (editor: None, wait: None).
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join(".clank/config.json"),
            r#"{"review": {"adhoc_feedback": true}}"#,
        );
        let cfg = load_with_home(tmp.path(), None).unwrap();
        assert!(cfg.diff.editor.is_none());
        assert!(cfg.diff.wait.is_none());
    }

    #[test]
    fn diff_config_loads_editor_and_wait() {
        // Test 1: full DiffConfig round-trip via load (the public
        // loader is what callers actually use).
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join(".clank/config.json"),
            r#"{
                "diff": {
                    "editor": {
                        "command": "emacsclient",
                        "args": ["-c", "{patch_file}"],
                        "env": {"DISPLAY": ":0"}
                    },
                    "wait": true
                }
            }"#,
        );
        let cfg = load_with_home(tmp.path(), None).unwrap();
        let editor = cfg.diff.editor.expect("editor present");
        assert_eq!(editor.command.as_deref(), Some("emacsclient"));
        assert_eq!(editor.args, vec!["-c".to_string(), "{patch_file}".into()]);
        assert_eq!(cfg.diff.wait, Some(true));
    }

    #[test]
    fn diff_wait_get_returns_effective_default_when_unset() {
        // Codex d861e85: catalog says default=false; consumer
        // uses unwrap_or(false). `clank config diff.wait`
        // should report "false", not "null", so the user sees
        // the same value the consumer will use.
        let tmp = tempfile::tempdir().unwrap();
        let cfg = load_with_home(tmp.path(), None).unwrap();
        assert_eq!(get_value(&cfg, "diff.wait"), "false");
    }

    #[test]
    fn diff_editor_subfields_merge_per_oq7() {
        // Codex caught on 8cccb87: apply_layer was replacing the
        // whole LaunchConfig instead of merging fields. Repo-scope
        // setting only `command` would drop user-scope `args` and
        // `env`.
        //
        // OQ7 pinned: field-by-field layering. User-scope sets
        // editor.command + editor.args + editor.env; repo-scope
        // sets only editor.command. Result: command overridden;
        // args + env preserved from user-scope.
        let tmp = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        write(
            &home.path().join(".clank/config.json"),
            r#"{
                "diff": {
                    "editor": {
                        "command": "vim",
                        "args": ["-no-plugin", "-N"],
                        "env": {"VIMRUNTIME": "/usr/share/vim"}
                    }
                }
            }"#,
        );
        write(
            &tmp.path().join(".clank/config.json"),
            r#"{"diff": {"editor": {"command": "emacsclient"}}}"#,
        );
        let cfg = load_with_home(tmp.path(), Some(home.path())).unwrap();
        let editor = cfg.diff.editor.expect("editor present");
        // Command overridden by repo-scope.
        assert_eq!(editor.command.as_deref(), Some("emacsclient"));
        // Args + env preserved from user-scope (repo-scope didn't
        // set them).
        assert_eq!(
            editor.args,
            vec!["-no-plugin".to_string(), "-N".to_string()],
            "user-scope args must survive when repo-scope didn't set them"
        );
        assert_eq!(
            editor.env.get("VIMRUNTIME").map(|s| s.as_str()),
            Some("/usr/share/vim"),
            "user-scope env must survive when repo-scope didn't set them"
        );
    }

    #[test]
    fn diff_editor_subfields_repo_args_replaces_user_args() {
        // Field-by-field doesn't deep-merge lists/maps — when
        // repo-scope DOES set args, it REPLACES the whole list.
        // (Same as how `clank agent config -- <args>` replaces them.)
        // Codex's OQ7 reasoning: each field is independently
        // overridden when present in the layer.
        let tmp = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        write(
            &home.path().join(".clank/config.json"),
            r#"{"diff": {"editor": {"command": "vim", "args": ["-A"]}}}"#,
        );
        write(
            &tmp.path().join(".clank/config.json"),
            r#"{"diff": {"editor": {"args": ["-B", "-C"]}}}"#,
        );
        let cfg = load_with_home(tmp.path(), Some(home.path())).unwrap();
        let editor = cfg.diff.editor.expect("editor present");
        // Command from user-scope (repo didn't set it).
        assert_eq!(editor.command.as_deref(), Some("vim"));
        // Args fully replaced by repo-scope.
        assert_eq!(editor.args, vec!["-B".to_string(), "-C".to_string()]);
    }

    #[test]
    fn diff_config_repo_scope_overrides_user_scope_field_by_field() {
        // Test 3: user-scope editor=vim, wait=false; repo-scope
        // editor=emacsclient. Result: editor=emacsclient (overridden),
        // wait=false (untouched in repo-scope). OQ7's
        // field-by-field layering semantic.
        let tmp = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        write(
            &home.path().join(".clank/config.json"),
            r#"{
                "diff": {
                    "editor": {"command": "vim"},
                    "wait": false
                }
            }"#,
        );
        write(
            &tmp.path().join(".clank/config.json"),
            r#"{
                "diff": {
                    "editor": {"command": "emacsclient"}
                }
            }"#,
        );
        let cfg = load_with_home(tmp.path(), Some(home.path())).unwrap();
        let editor = cfg.diff.editor.expect("editor present");
        assert_eq!(editor.command.as_deref(), Some("emacsclient"));
        // wait was NOT overridden by repo-scope (repo-scope didn't
        // set it), so user-scope's value survives.
        assert_eq!(cfg.diff.wait, Some(false));
    }

    #[test]
    fn a_section_of_the_wrong_type_is_an_error_not_a_skipped_layer() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let user_cfg = clank_user_config::path(home.path());
        write(&user_cfg, r#"{"finish": {"autosquash": "yes"}}"#);
        let err = format!(
            "{:#}",
            load_with_home(tmp.path(), Some(home.path())).unwrap_err()
        );
        assert!(
            err.contains(&user_cfg.display().to_string()) && err.contains("malformed"),
            "{err}"
        );
    }

    #[test]
    fn hooks_section_round_trips_through_apply_layer() {
        // typed-config-dogfood Phase 1 acceptance gate.
        // Writes via the typed RepoConfigFile + HooksSection path,
        // reads via apply_layer (the layering loader). The two paths
        // MUST produce equivalent in-memory Config.hooks results
        // — without this test, the round-trip and layering paths
        // could drift silently and most consumers go through
        // apply_layer.
        let tmp = tempfile::tempdir().unwrap();
        let file = RepoConfigFile {
            hooks: Some(HooksSection {
                blocked: Some(Some("echo hello".into())),
                ..Default::default()
            }),
            ..Default::default()
        };
        let path = tmp.path().join(".clank/config.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string_pretty(&file).unwrap()).unwrap();
        let cfg = load_with_home(tmp.path(), None).unwrap();
        assert_eq!(
            cfg.hooks.get(&HookEvent::Blocked),
            Some(&Some("echo hello".to_string())),
            "blocked hook should round-trip; cfg.hooks={:?}",
            cfg.hooks
        );
        assert_eq!(cfg.hooks.len(), 1);
    }

    #[test]
    fn hooks_section_forward_compat_unknown_event_preserved() {
        // Ruthless review of b6323be: HooksSection's `extra`
        // catchall preserves unknown hook event names on
        // round-trip. Without the per-section `extra`, serde
        // would silently drop them.
        let raw = r#"{
            "hooks": {
                "blocked": "echo m",
                "some_future_event": "echo future"
            }
        }"#;
        let parsed: RepoConfigFile = serde_json::from_str(raw).unwrap();
        let hooks = parsed.hooks.as_ref().expect("hooks section present");
        assert_eq!(hooks.blocked, Some(Some("echo m".to_string())));
        assert_eq!(
            hooks.extra.get("some_future_event"),
            Some(&serde_json::Value::String("echo future".to_string())),
            "unknown hook event must land in hooks.extra; got: {:?}",
            hooks.extra
        );
        // Re-serialize and assert the unknown key survives the
        // round trip.
        let out = serde_json::to_string(&parsed).unwrap();
        assert!(
            out.contains("some_future_event"),
            "forward-compat hook key must survive serialize; got: {out}"
        );
    }

    #[test]
    fn hooks_section_forward_compat_preserves_non_string_unknown_hook_value() {
        // Codex caught on 2706484: HooksSection.extra was typed
        // as BTreeMap<String, Option<String>>, so any unknown
        // hook whose value was NOT a string/null would make
        // serde refuse to parse the file. A newer clank that
        // writes a richer hook shape (object, array, number)
        // would have broken an older clank's read-modify-write.
        //
        // Fix: extra is BTreeMap<String, serde_json::Value> so
        // any JSON value round-trips intact.
        let raw = r#"{
            "hooks": {
                "blocked": "echo m",
                "future_object_hook": {"cmd": "x", "args": ["a", "b"]},
                "future_array_hook": ["echo", "first", "echo", "second"],
                "future_number_hook": 42
            }
        }"#;
        let parsed: RepoConfigFile = serde_json::from_str(raw).expect(
            "non-string unknown hook values must NOT cause deserialize failure — \
             that would break forward-compat",
        );
        let hooks = parsed.hooks.as_ref().expect("hooks section present");
        // Known typed field still parsed normally.
        assert_eq!(hooks.blocked, Some(Some("echo m".to_string())));
        // Non-string values preserved as raw Value.
        assert!(hooks.extra.get("future_object_hook").unwrap().is_object());
        assert!(hooks.extra.get("future_array_hook").unwrap().is_array());
        assert_eq!(
            hooks.extra.get("future_number_hook").unwrap().as_i64(),
            Some(42)
        );
        // Round-trip preserves them all.
        let out = serde_json::to_string(&parsed).unwrap();
        assert!(out.contains("future_object_hook"));
        assert!(out.contains("future_array_hook"));
        assert!(out.contains("future_number_hook"));
        assert!(out.contains("\"cmd\":\"x\""));
    }

    #[test]
    fn review_section_legacy_aliases_round_trip_canonical() {
        // Codex caught on 9218aa9: ReviewSection was missing the
        // legacy `force_review_on_misc_commits` /
        // `force_review_on_plan_commits` aliases ReviewFile has.
        // Round-trip path would lose these values on agent
        // mutation. Fix: aliases accepted on deserialize,
        // canonicalized on reserialize.
        let legacy_json = r#"{
            "force_review_on_misc_commits": true,
            "force_review_on_plan_commits": false
        }"#;
        let parsed: ReviewSection = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.adhoc_feedback, Some(true));
        assert_eq!(parsed.plan_feedback, Some(false));
        // Reserialize: canonical names.
        let out = serde_json::to_string(&parsed).unwrap();
        assert!(
            out.contains(r#""adhoc_feedback":true"#),
            "should canonicalize to adhoc_feedback; got: {out}"
        );
        assert!(
            out.contains(r#""plan_feedback":false"#),
            "should canonicalize to plan_feedback; got: {out}"
        );
        assert!(
            !out.contains("force_review_on"),
            "legacy keys must NOT appear in serialized output; got: {out}"
        );
    }

    #[test]
    fn repo_config_with_legacy_review_keys_round_trips() {
        // Full round-trip: a RepoConfigFile with legacy review
        // keys deserializes, reserializes with canonical keys,
        // and preserves the values.
        let legacy_json = r#"{
            "review": {
                "force_review_on_misc_commits": true,
                "force_review_on_plan_commits": true
            }
        }"#;
        let parsed: RepoConfigFile = serde_json::from_str(legacy_json).unwrap();
        let review = parsed.review.as_ref().expect("review section present");
        assert_eq!(review.adhoc_feedback, Some(true));
        assert_eq!(review.plan_feedback, Some(true));
        // Reserialize and confirm.
        let out = serde_json::to_string(&parsed).unwrap();
        assert!(out.contains(r#""adhoc_feedback":true"#));
        assert!(out.contains(r#""plan_feedback":true"#));
        assert!(!out.contains("force_review_on"));
    }

    #[test]
    fn config_json_exposes_only_the_supported_hook() {
        // The JSON output has the one supported hook and no retired
        // wait-hook keys. Key order is irrelevant.
        let mut cfg = Config::default();
        cfg.hooks
            .insert(HookEvent::Blocked, Some("notify".to_string()));
        cfg.diff.editor = Some(LaunchConfig {
            command: Some("vim".to_string()),
            args: vec!["-c".to_string()],
            env: Default::default(),
            ..Default::default()
        });
        cfg.diff.wait = Some(true);

        assert_eq!(
            serde_json::to_value(ConfigJson::from(&cfg)).unwrap(),
            serde_json::json!({
                "review": {
                    "adhoc_feedback": cfg.review.adhoc_feedback,
                    "plan_feedback": cfg.review.plan_feedback,
                    "require_commit_prefix": cfg.review.require_commit_prefix,
                },
                "hooks": {
                    "blocked": cfg.hooks.get(&HookEvent::Blocked),
                },
                "diff": {
                    "editor": cfg.diff.editor,
                    "wait": cfg.diff.wait,
                },
                "finish": {
                    "autosquash": cfg.finish.autosquash,
                },
                "recovery": {
                    "blind_nudge": null,
                    "stall_warn": 2400,
                    "stall_nudge": 300,
                }
            })
        );
    }

    #[test]
    fn set_key_if_absent_seeds_only_when_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        // Absent → writes, returns true.
        assert!(set_user_key_if_absent(home, &["finish", "autosquash"], "true", "bool").unwrap());
        assert!(user_key_present(home, &["finish", "autosquash"]).unwrap());
        assert!(load_isolated(tmp.path()).finish.autosquash);
        // Present (true) → no-op, returns false.
        assert!(!set_user_key_if_absent(home, &["finish", "autosquash"], "true", "bool").unwrap());
        // An explicit `false` is PRESERVED (first-run seed never clobbers it).
        set_user_key(home, &["finish", "autosquash"], "false", "bool").unwrap();
        assert!(
            !set_user_key_if_absent(home, &["finish", "autosquash"], "true", "bool").unwrap(),
            "explicit false counts as present → not re-seeded"
        );
        assert!(!load_isolated(tmp.path()).finish.autosquash);
    }

    /// A global set with a library mutation placed between its read and its
    /// write, a removal and then an addition: the mutation waits for the
    /// set, and neither the setting nor the removal or addition is lost. The
    /// mutation is given a moment to finish first, which it can do only if
    /// it does not share the set's transaction.
    #[test]
    fn a_global_set_racing_a_library_mutation_loses_neither() {
        use crate::cli::agent::{declare_global_agent, remove_global_agent};
        let label = clank_core::ids::AgentLabel::parse("site-a").unwrap();
        let desc = || crate::cli::teams_config::AgentDescription {
            tool: clank_core::Tool::Codex,
            launch: None,
            initial_prompt: None,
        };
        for remove in [true, false] {
            let home = tempfile::tempdir().unwrap();
            if remove {
                declare_global_agent(home.path(), &label, desc()).unwrap();
            }
            let other: std::sync::Arc<std::sync::Mutex<Option<std::thread::JoinHandle<()>>>> =
                Default::default();
            let slot = other.clone();
            let (h, l) = (home.path().to_path_buf(), label.clone());
            clank_user_config::on_next_read(move || {
                let (done, finished) = std::sync::mpsc::channel();
                *slot.lock().unwrap() = Some(std::thread::spawn(move || {
                    if remove {
                        remove_global_agent(&h, &l).unwrap();
                    } else {
                        declare_global_agent(&h, &l, desc()).unwrap();
                    }
                    let _ = done.send(());
                }));
                let _ = finished.recv_timeout(std::time::Duration::from_millis(300));
            });
            set_user_key(home.path(), &["finish", "autosquash"], "false", "bool").unwrap();
            other
                .lock()
                .unwrap()
                .take()
                .expect("the hook ran")
                .join()
                .unwrap();
            assert!(
                user_key_present(home.path(), &["finish", "autosquash"]).unwrap(),
                "remove={remove}: the setting was lost"
            );
            let agents = crate::cli::team::read_user_config(home.path())
                .unwrap()
                .agents;
            assert_eq!(agents.is_empty(), remove, "remove={remove}: {agents:?}");
        }
    }

    #[test]
    fn user_key_present_false_for_missing_file_and_key() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join(".clank/config.json");
        assert!(
            !user_key_present(tmp.path(), &["finish", "autosquash"]).unwrap(),
            "missing file"
        );
        write(&p, r#"{"review":{"adhoc_feedback":true}}"#);
        assert!(
            !user_key_present(tmp.path(), &["finish", "autosquash"]).unwrap(),
            "missing key"
        );
    }

    /// The stall keys default to 40m and 5m, and a repo's value replaces
    /// the global one key by key, `off` included.
    #[test]
    fn recovery_stall_keys_layer_field_by_field() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let cfg = load_isolated(tmp.path()).recovery;
        assert_eq!((cfg.stall_warn, cfg.stall_nudge), (Some(2400), Some(300)));
        write(
            &home.path().join(".clank/config.json"),
            r#"{"recovery":{"stall_warn":"30m","stall_nudge":"10m"}}"#,
        );
        write(
            &tmp.path().join(".clank/config.json"),
            r#"{"recovery":{"stall_nudge":"off"}}"#,
        );
        let cfg = load_with_home(tmp.path(), Some(home.path())).unwrap();
        assert_eq!(
            (cfg.recovery.stall_warn, cfg.recovery.stall_nudge),
            (Some(1800), None)
        );
        assert_eq!(get_value(&cfg, "recovery.stall_warn"), "30m");
        assert_eq!(get_value(&cfg, "recovery.stall_nudge"), "off");
        let kvs = resolve_key_values_with_home(tmp.path(), Some(home.path())).unwrap();
        let source = |key: &str| kvs.iter().find(|kv| kv.key == key).unwrap().source;
        assert_eq!(source("recovery.stall_warn"), ValueSource::User);
        assert_eq!(source("recovery.stall_nudge"), ValueSource::Repo);
        write(
            &tmp.path().join(".clank/config.json"),
            r#"{"recovery":{"stall_warn":"off"}}"#,
        );
        assert_eq!(
            load_with_home(tmp.path(), Some(home.path()))
                .unwrap()
                .recovery
                .stall(),
            None
        );
    }

    /// `open.<ext>` is an argv list per extension, keyed without case or
    /// a leading dot; the repo's entry replaces the user's for that
    /// extension only, and an entry naming no program is refused.
    #[test]
    fn open_programs_layer_per_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        assert!(load_isolated(tmp.path()).open.is_empty());
        write(
            &home.path().join(".clank/config.json"),
            r#"{"open":{"md":["glow","-p"],"rs":["hx"]}}"#,
        );
        write(
            &tmp.path().join(".clank/config.json"),
            r#"{"open":{".RS":["nvim","-c","set ro"]}}"#,
        );
        let cfg = load_with_home(tmp.path(), Some(home.path())).unwrap();
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            cfg.open,
            BTreeMap::from([
                ("md".to_string(), words(&["glow", "-p"])),
                ("rs".to_string(), words(&["nvim", "-c", "set ro"])),
            ])
        );
        write(
            &tmp.path().join(".clank/config.json"),
            r#"{"open":{"rs":[]}}"#,
        );
        let err = format!(
            "{:#}",
            load_with_home(tmp.path(), Some(home.path())).unwrap_err()
        );
        assert!(err.contains("open.rs: names no program"), "{err}");
    }

    #[test]
    fn finish_autosquash_defaults_false() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!load_isolated(tmp.path()).finish.autosquash);
    }

    #[test]
    fn finish_autosquash_repo_shadows_global() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        write(
            &home.path().join(".clank/config.json"),
            r#"{"finish":{"autosquash":false}}"#,
        );
        write(
            &tmp.path().join(".clank/config.json"),
            r#"{"finish":{"autosquash":true}}"#,
        );
        assert!(
            load_with_home(tmp.path(), Some(home.path()))
                .unwrap()
                .finish
                .autosquash,
            "repo true shadows global false"
        );
    }

    #[test]
    fn finish_autosquash_from_global_when_repo_unset() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        write(
            &home.path().join(".clank/config.json"),
            r#"{"finish":{"autosquash":true}}"#,
        );
        assert!(
            load_with_home(tmp.path(), Some(home.path()))
                .unwrap()
                .finish
                .autosquash,
            "global autosquash applies when repo doesn't set it"
        );
    }

    #[test]
    fn finish_autosquash_set_round_trips_repo_source() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".clank")).unwrap();
        set_repo_key(tmp.path(), &["finish", "autosquash"], "true", "bool").unwrap();
        assert!(load_isolated(tmp.path()).finish.autosquash);
        let kvs = resolve_key_values_with_home(tmp.path(), None).unwrap();
        let kv = kvs.iter().find(|kv| kv.key == "finish.autosquash").unwrap();
        assert_eq!(kv.value, "true");
        assert_eq!(kv.source, ValueSource::Repo);
    }

    /// `recovery.blind_nudge`: off unless set, a duration or `off` when it
    /// is, and a value it cannot read leaves the default standing.
    #[test]
    fn recovery_blind_nudge_reads_a_duration_or_off() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(load_isolated(tmp.path()).recovery.blind_nudge, None);
        for (raw, want, shown) in [
            ("90m", Some(5400), "90m"),
            ("1h", Some(3600), "1h"),
            ("45s", Some(45), "45s"),
            ("off", None, "off"),
            ("0", None, "off"),
        ] {
            write(
                &tmp.path().join(".clank/config.json"),
                &format!(r#"{{"recovery":{{"blind_nudge":"{raw}"}}}}"#),
            );
            let cfg = load_isolated(tmp.path());
            assert_eq!(cfg.recovery.blind_nudge, want, "{raw}");
            assert_eq!(get_value(&cfg, "recovery.blind_nudge"), shown, "{raw}");
        }
        write(
            &tmp.path().join(".clank/config.json"),
            r#"{"recovery":{"blind_nudge":"soon"}}"#,
        );
        let err = format!("{:#}", load_with_home(tmp.path(), None).unwrap_err());
        assert!(err.contains("recovery.blind_nudge"), "{err}");
        assert!(
            set_repo_key(tmp.path(), &["diff", "wait"], "true", "bool").is_err(),
            "no edit is admitted beside a setting no reader accepts"
        );
        std::fs::remove_file(tmp.path().join(".clank/config.json")).unwrap();
        set_repo_key(
            tmp.path(),
            &["recovery", "blind_nudge"],
            "off",
            "duration|off",
        )
        .unwrap();
        let kvs = resolve_key_values_with_home(tmp.path(), None).unwrap();
        let kv = kvs
            .iter()
            .find(|kv| kv.key == "recovery.blind_nudge")
            .unwrap();
        assert_eq!((kv.value.as_str(), kv.source), ("off", ValueSource::Repo));
    }

    #[test]
    fn global_set_writes_user_scope_reported_as_user_source() {
        // `--global` writes the user-scope config; the effective value
        // reads back with source User (a repo value would shadow it).
        let tmp = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        set_user_key(home.path(), &["finish", "autosquash"], "true", "bool").unwrap();
        let kvs = resolve_key_values_with_home(tmp.path(), Some(home.path())).unwrap();
        let kv = kvs.iter().find(|kv| kv.key == "finish.autosquash").unwrap();
        assert_eq!(kv.value, "true");
        assert_eq!(kv.source, ValueSource::User, "global write is user-scope");
    }

    #[test]
    fn explicit_bool_equal_to_default_shows_repo_source() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join(".clank/config.json"),
            r#"{"review": {"adhoc_feedback": true}}"#,
        );
        let kvs = resolve_key_values_with_home(tmp.path(), None).unwrap();
        let kv = kvs
            .iter()
            .find(|kv| kv.key == "review.adhoc_feedback")
            .unwrap();
        assert_eq!(kv.source, ValueSource::Repo);
    }
}
