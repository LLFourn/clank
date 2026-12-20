//! `clank doctor` — diagnose whether the clank integration is
//! correctly set up across all three scopes (repo, user-wide,
//! current session). Reads the same loaders the rest of the CLI
//! uses so it catches drift between on-disk state and what the
//! resolver / stop-hook will see.
//!
//! Exit code: 0 if all checks are OK/Warn; 1 if any are Fail.

use std::path::{Path, PathBuf};

use super::DoctorArgs;
use crate::agent_env::{Ambient, detect_session_in, explicit_label_in, resolve_identity_in};
use crate::agent_store::{agent_config_path, agents_root, load_agent_config};
use crate::cli::opencode_session::Stored;
use crate::cli::teams_config::AgentDescription;
use clank_core::agent_config::LaunchConfig;
use clank_core::ids::AgentLabel;

/// Sentinel returned by [`run`] when one or more checks failed.
/// Routed to exit code 1 by `main::exit_code_for`. Defining it as
/// a typed error (rather than calling `std::process::exit`
/// directly) keeps the only direct-exit caller in the binary the
/// stop-hook adapter, which has its own per-tool exit protocol.
#[derive(Debug)]
pub struct DoctorFailed;

impl std::fmt::Display for DoctorFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("clank doctor: one or more checks failed")
    }
}

impl std::error::Error for DoctorFailed {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone)]
pub struct CheckResult {
    pub section: &'static str,
    pub name: String,
    pub status: CheckStatus,
    pub message: String,
}

impl CheckResult {
    fn ok(section: &'static str, name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            section,
            name: name.into(),
            status: CheckStatus::Ok,
            message: message.into(),
        }
    }
    fn warn(section: &'static str, name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            section,
            name: name.into(),
            status: CheckStatus::Warn,
            message: message.into(),
        }
    }
    fn fail(section: &'static str, name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            section,
            name: name.into(),
            status: CheckStatus::Fail,
            message: message.into(),
        }
    }
}

pub async fn run(args: DoctorArgs) -> anyhow::Result<()> {
    let mut results: Vec<CheckResult> = Vec::new();

    // Repo scope — skip if we're not in a clank-initialized repo.
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let repo = super::resolve_repo(args.repo.as_deref()).ok();
    results.extend(config_checks(repo.as_deref(), home.as_deref()));
    if let Some(repo) = repo.as_deref() {
        // Probed ONCE at the command boundary, so `repo_checks` stays
        // deterministic and spawns nothing. Reported even outside a
        // zellij session: before opening one is exactly when learning
        // your client cannot place panes is useful.
        results.extend(repo_checks(
            repo,
            home.as_deref(),
            Some(crate::cli::open_zellij::placement_capability()),
        ));
    } else {
        results.push(CheckResult::warn(
            "repo",
            "repo",
            "not inside a git repo (skipping repo checks)",
        ));
    }

    // Installed assets follow configured launch profiles; unconfigured tools
    // retain inherited/default user-scope checks.
    results.extend(user_checks(repo.as_deref()).await);

    // Probed once per distinct Claude executable at the command boundary,
    // in scratch directories, so `provider_user_checks` spawns no more.
    for program in claude_programs(repo.as_deref()) {
        let probe = super::setup::probe_claude_store(&program).await;
        results.push(store_contract_check(&program, &probe));
    }

    // Explicit command boundary only: bounded native handshake per distinct
    // configured Grok provider. No probe runs in an idle lifecycle callback.
    results.extend(grok_checks(repo.as_deref(), home.as_deref()).await);

    if let Some(repo) = repo.as_deref() {
        let now = time::OffsetDateTime::now_utc().unix_timestamp().max(0) as u64;
        results.extend(opencode_plugin_checks(
            repo,
            home.as_deref(),
            &|launch, session| {
                use crate::cli::opencode_fork::Api;
                let backend = crate::cli::agent::opencode_backend(repo, launch);
                crate::cli::opencode_fork::Cli.stored(&backend, session)
            },
            now,
        ));
    }

    if let Some(repo) = repo.as_deref() {
        results.extend(opencode_idle_unload_checks(repo, home.as_deref()));
    }

    if let Some(cwd) = crate::agent_env::Process.cwd() {
        results.extend(fixture_drift(&VersionProbe {
            cwd: repo.as_deref().unwrap_or(&cwd),
        }));
    }

    // Session scope — only meaningful inside an agent.
    results.extend(session_checks(repo.as_deref(), &crate::agent_env::Process));

    render(&results, args.json)?;

    if results
        .iter()
        .any(|r| matches!(r.status, CheckStatus::Fail))
    {
        return Err(DoctorFailed.into());
    }
    Ok(())
}

/// What a harness's installed version is: `Ok(None)` when it is not
/// installed.
pub(crate) trait InstalledVersion {
    fn of(&self, tool: clank_core::Tool) -> Result<Option<String>, String>;
}

/// Each harness's own `--version`, run on the executable a launch would
/// find from `cwd`.
struct VersionProbe<'a> {
    cwd: &'a Path,
}

impl InstalledVersion for VersionProbe<'_> {
    fn of(&self, tool: clank_core::Tool) -> Result<Option<String>, String> {
        use crate::proc_run::{Out, Spec};
        let Some(exe) = super::agent::launch_executable(tool, None, self.cwd) else {
            return Ok(None);
        };
        let out = crate::proc_run::run_blocking(
            Spec::new(&exe)
                .arg("--version")
                .cwd(self.cwd)
                .stdout(Out::Capture { cap: 1 << 16 })
                .stderr(Out::Capture { cap: 1 << 16 }),
            std::time::Duration::from_secs(10),
        )
        .map_err(|e| format!("{}: {e}", exe.display()))?;
        let printed = String::from_utf8_lossy(&out.stdout);
        clank_core::harness::version_in(&printed)
            .map(|v| Some(v.to_string()))
            .ok_or_else(|| format!("{} --version printed `{}`", exe.display(), printed.trim()))
    }
}

/// Whether each installed harness is the version its recorded hook
/// payloads came from. A payload recorded under another version, or under
/// one nobody wrote down, may no longer be what that harness sends.
pub(crate) fn fixture_drift(installed: &dyn InstalledVersion) -> Vec<CheckResult> {
    const SECTION: &str = "harness fixtures";
    let mut out = Vec::new();
    for adapter in clank_core::harness::all() {
        let name = adapter.tool.as_str();
        let manifest = match adapter.manifest() {
            Ok(m) => m,
            Err(e) => {
                out.push(CheckResult::warn(SECTION, name, e));
                continue;
            }
        };
        if manifest.recorded.is_empty() {
            continue;
        }
        let version = match installed.of(adapter.tool) {
            Ok(Some(version)) => version,
            Ok(None) => continue,
            Err(why) => {
                out.push(CheckResult::warn(
                    SECTION,
                    name,
                    format!("cannot read the installed version: {why}"),
                ));
                continue;
            }
        };
        let drifted = manifest.drifted(&version);
        out.push(match drifted.is_empty() {
            true => CheckResult::ok(
                SECTION,
                name,
                format!("{version} installed; every recorded payload is from it"),
            ),
            false => CheckResult::warn(
                SECTION,
                name,
                format!(
                    "{version} installed, but these payloads were recorded with another \
                     version; re-record them under crates/core/tests/fixtures/{name}/: {}",
                    drifted
                        .iter()
                        .map(|r| format!("{} ({})", r.file, r.version))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
        });
    }
    out
}

/// Each config document this build reads, as ok, missing, malformed or
/// too new: the user's, the repo's and every agent's. A document that
/// cannot be read is a failure, since every command that needs it
/// refuses to run.
pub fn config_checks(repo: Option<&Path>, home: Option<&Path>) -> Vec<CheckResult> {
    const SECTION: &str = "config";
    let mut out = Vec::new();
    if let Some(home) = home {
        let path = clank_user_config::path(home);
        out.push(document_check(
            SECTION,
            &path,
            crate::cli::team::read_user_config(home).map(|_| path.exists()),
        ));
    }
    let Some(repo) = repo else { return out };
    use crate::agent_store::repo_config::{self, Prior};
    let path = repo_config::path(repo);
    out.push(match repo_config::read_prior(repo) {
        Ok(Prior::Legacy) => CheckResult::fail(
            SECTION,
            path.display().to_string(),
            "legacy: uses the old team schema; re-run `clank init` to recreate it",
        ),
        other => document_check(SECTION, &path, other.map(|p| !matches!(p, Prior::Absent))),
    });
    if let Ok(dirs) = std::fs::read_dir(agents_root(repo)) {
        let mut labels: Vec<AgentLabel> = dirs
            .flatten()
            .filter_map(|d| AgentLabel::parse(d.file_name().to_str()?).ok())
            .collect();
        labels.sort();
        for label in labels {
            let path = agent_config_path(repo, &label);
            if path.exists() {
                out.push(document_check(
                    SECTION,
                    &path,
                    load_agent_config(repo, &label).map(|c| c.is_some()),
                ));
            }
        }
    }
    out
}

/// One document's check from its reader's answer: `Ok(present)`, or the
/// error it refused with.
fn document_check(section: &'static str, path: &Path, read: anyhow::Result<bool>) -> CheckResult {
    use clank_user_config::versioned::Refusal;
    let name = path.display().to_string();
    match read {
        Ok(true) => CheckResult::ok(section, name, "ok"),
        Ok(false) => CheckResult::ok(section, name, "missing (nothing set here)"),
        Err(e) => match e.downcast_ref::<Refusal>() {
            Some(Refusal::TooNew { .. }) => {
                CheckResult::fail(section, name, format!("too new: {e:#}"))
            }
            Some(Refusal::Malformed { .. }) => {
                CheckResult::fail(section, name, format!("malformed: {e:#}"))
            }
            None => CheckResult::fail(section, name, format!("unreadable: {e:#}")),
        },
    }
}

async fn grok_checks(repo: Option<&Path>, home: Option<&Path>) -> Vec<CheckResult> {
    use clank_core::{AutoMode, Tool};
    let mut out = Vec::new();
    let mut profiles = Vec::new();
    let registered =
        match repo.map(|repo| crate::agent_store::try_resolve_via_team_with(repo, home)) {
            Some(Err(e)) => {
                out.push(CheckResult::fail(
                    "repo",
                    "Grok profiles",
                    format!("not checked: the roster cannot be read: {e:#}"),
                ));
                None
            }
            Some(Ok(set)) => set,
            None => None,
        };
    if let Some(repo) = repo
        && let Some(set) = registered
    {
        let mut members = vec![(set.master.clone(), set.master_desc.clone())];
        members.extend(
            set.members
                .iter()
                .map(|m| (m.label.clone(), m.desc.clone())),
        );
        for (label, desc) in members {
            let (Ok(cfg), Ok(bound)) = (
                load_agent_config(repo, &label),
                crate::agent_store::binding(repo, &label),
            ) else {
                continue; // repo checks already report invalid agent state
            };
            let tool = bound
                .as_ref()
                .map(|s| s.tool)
                .or_else(|| {
                    super::fork::load_fork_spec(repo, &label)
                        .ok()
                        .flatten()
                        .map(|s| s.tool)
                })
                .unwrap_or(desc.tool);
            if tool != Tool::Grok {
                continue;
            }
            match super::grok_launch::Provider::resolve(desc.launch.as_ref(), repo) {
                    Ok(provider) => {
                        let profile_home = provider.env.get("HOME").map(PathBuf::from)
                            .or_else(|| home.map(Path::to_owned))
                            .map(|path| if path.is_absolute() { path } else { repo.join(path) });
                        let automatic = match super::team::resolve_effective_auto_mode(
                            cfg.as_ref(), profile_home.as_deref(),
                        ) {
                            Ok(mode) => mode == AutoMode::On,
                            Err(e) => {
                                out.push(CheckResult::fail("repo", format!("Grok {label} auto mode"), format!("{e:#}")));
                                false
                            }
                        };
                        profiles.push((label.to_string(), repo.to_owned(), provider, automatic));
                    }
                    Err(_) => out.push(CheckResult::fail("repo", format!("Grok {label} profile"), "invalid managed session/cwd options or missing provider home; check this launch profile")),
                }
        }
    }
    if profiles.is_empty() {
        let cwd = repo
            .map(Path::to_owned)
            .or_else(|| std::env::current_dir().ok());
        if let Some(cwd) = cwd
            && let Ok(provider) = super::grok_launch::Provider::resolve(None, &cwd)
        {
            profiles.push(("default".into(), cwd, provider, false));
        }
    }
    let mut probes = std::collections::BTreeMap::new();
    let mut asset_roots = std::collections::BTreeSet::new();
    for (label, cwd, provider, automatic) in profiles {
        // Reuse one probe for identical executable/options/env/cwd, without
        // exposing any profile values or initialize account metadata.
        let key = (
            provider.program.clone(),
            provider.args.clone(),
            provider.env.clone(),
            cwd.clone(),
        );
        let capabilities = if let Some(cap) = probes.get(&key) {
            cap
        } else {
            probes.insert(key.clone(), super::grok_setup::probe(&provider, &cwd).await);
            probes.get(&key).unwrap()
        };
        out.extend(grok_report(&label, &provider, automatic, capabilities));
        let profile_home = provider
            .env
            .get("HOME")
            .map(PathBuf::from)
            .or_else(|| home.map(Path::to_owned));
        let profile_home = profile_home.map(|home| {
            if home.is_absolute() {
                home
            } else {
                cwd.join(home)
            }
        });
        if let Some(home) = profile_home
            .as_deref()
            .filter(|_| asset_roots.insert(provider.root.clone()))
        {
            let obsolete = provider.root.join("skills/clank/SKILL.md");
            if obsolete.exists() {
                out.push(CheckResult::warn("user", format!("Grok {label} obsolete skill"), "pre-split clank skill can shadow current role guidance; re-run setup for this profile"));
            }
            for asset in super::setup::user_asset_inventory(false)
                .into_iter()
                .filter(|a| a.rel.starts_with(".grok/"))
            {
                let (root, asset) = super::grok_setup::asset_location(home, &provider.root, asset);
                out.push(check_setup_asset(
                    &root,
                    &asset,
                    &super::setup::load_manifest(&root),
                ));
            }
        }
    }
    out
}

pub(super) fn grok_report(
    label: &str,
    provider: &super::grok_launch::Provider,
    automatic: bool,
    capabilities: &super::grok_setup::Capabilities,
) -> Vec<CheckResult> {
    let section = if label == "default" { "user" } else { "repo" };
    let failure = |name, message| {
        if automatic {
            CheckResult::fail(section, name, message)
        } else {
            CheckResult::warn(section, name, message)
        }
    };
    let adapter = match super::grok_setup::validate_hooks(provider) {
        Ok(()) => CheckResult::ok(
            section,
            format!("Grok {label} native adapter"),
            format!(
                "complete adapter configured at {}; runtime loading has not been verified",
                super::grok_setup::hook_path(provider).display()
            ),
        ),
        Err(e) => failure(
            format!("Grok {label} native adapter"),
            format!(
                "{e:#}; run clank setup{}",
                if label == "default" {
                    String::new()
                } else {
                    format!(" --grok-agent {label} --repo <repo>")
                }
            ),
        ),
    };
    let advertised = if capabilities.candidate {
        CheckResult::ok(
            section,
            format!("Grok {label} advertised gates"),
            capabilities.description(),
        )
    } else {
        failure(
            format!("Grok {label} advertised gates"),
            capabilities.description(),
        )
    };
    vec![
        adapter,
        advertised,
        CheckResult::warn(
            section,
            format!("Grok {label} continuation evidence"),
            "initialize does not advertise enabled background completion notifications or prove model reaction. Verify Grok's completion-to-model channel and a real delivered-work reaction before treating automatic wake as healthy; no delivery acknowledges work.",
        ),
    ]
}

/// Repo-scope checks. `home` is explicit (not read from `$HOME`)
/// so in-process callers (tests) control team resolution. `pub`
/// for in-process assertion. Plan: dogfood-init-setup-in-tests
/// (Phase B).
pub fn repo_checks(
    repo: &Path,
    home: Option<&Path>,
    placement: Option<crate::cli::open_zellij::PlacementCapability>,
) -> Vec<CheckResult> {
    let mut out: Vec<CheckResult> = Vec::new();
    const SECTION: &str = "repo";

    out.push(check_clank_gitignore(repo));
    out.extend(check_post_rewrite_hook(repo));

    // The `.clank/.gitignore` allow-list keeps only plans/ + finished/
    // tracked; everything else under .clank/ is local.
    out.push(check_gitignore_probe(repo, ".clank/plans/x.md", true));
    out.push(check_gitignore_probe(repo, ".clank/finished/x", true));

    // The root `.gitignore` should carry NO `.clank/` rules — the
    // single-source `.clank/.gitignore` allow-list owns them. Leftovers are
    // redundant and a drift hazard.
    out.push(check_root_has_no_clank_rules(repo));

    // User zellij layout template, when configured: parse + marker
    // presence (`zellij-layout-config-around-agent-panes`). Checked
    // BEFORE the team-resolution early-returns so a broken template
    // surfaces at doctor time even on a teamless repo — never at
    // `open` time.
    // A user config that cannot be read is reported by `config_checks`.
    if let Some(template) = home
        .map(crate::cli::team::read_user_config)
        .transpose()
        .ok()
        .flatten()
        .and_then(|cfg| cfg.zellij.and_then(|z| z.layout))
    {
        match crate::cli::open_zellij::validate_template(&template) {
            Ok(()) => out.push(CheckResult::ok(
                SECTION,
                "zellij layout template",
                "parses and contains the `clank_agents` marker".to_string(),
            )),
            Err(e) => out.push(CheckResult::fail(
                SECTION,
                "zellij layout template",
                format!("{e:#}"),
            )),
        }
    }

    // Pane placement needs `zellij action override-layout`; without it
    // reviewers are never stacked and the only symptom is a wrong
    // arrangement — which is how this reached us as "zellij is slow
    // and unreliable" (zellij-pane-placement-and-cost). The result is
    // INJECTED rather than probed here: probing inside `repo_checks`
    // made every doctor test spawn the real binary whenever tests ran
    // inside zellij, a hidden process dependency this repo's test
    // boundary forbids (codex on 0e1522b).
    if let Some(cap) = placement {
        use crate::cli::open_zellij::PlacementCapability as P;
        let name = "zellij pane placement";
        match cap {
            // Silent while the console was the fallback. It is not:
            // zellij is the workspace, and a machine without it can
            // run everything except `clank open` — which is exactly
            // what someone reading `doctor` before opening needs to
            // know (zellij-is-the-workspace).
            P::NoZellij => out.push(CheckResult::warn(
                SECTION,
                "zellij",
                "zellij is not installed (or not on PATH). Everything but `clank \
                 open` works without it; `clank open` runs the team in a zellij \
                 session. Install it from https://zellij.dev."
                    .to_string(),
            )),
            P::ClientSupports => out.push(CheckResult::ok(
                SECTION,
                name,
                "`override-layout` available in the zellij client — roster \
                 changes can be placed (a session started by an OLDER binary \
                 may still reject it until restarted)"
                    .to_string(),
            )),
            P::ClientTooOld => out.push(CheckResult::warn(
                SECTION,
                name,
                "this zellij has no `override-layout` (zellij 0.45): roster \
                 changes are not placed — a promoted master stays in the \
                 stack, an added reviewer lands loose — and alt+[ / alt+] \
                 apply the arrangement from when the session was opened. \
                 Upgrade zellij."
                    .to_string(),
            )),
        }
    }

    // Per-agent checks: registration comes from the resolved team
    // set (`teams-based-agent-registration`). Join skeleton state,
    // and flag orphan skeletons (present on disk, not registered).
    let registered = match crate::agent_store::try_resolve_via_team_with(repo, home) {
        Ok(Some(set)) => set,
        Ok(None) => {
            out.push(CheckResult::warn(
                SECTION,
                "agents",
                "this repo has no agents configured; run `clank agent add <name>` (the first \
                 agent becomes master) or `clank init --team <name>` to register agents"
                    .to_string(),
            ));
            return out;
        }
        Err(e) => {
            out.push(CheckResult::fail(
                SECTION,
                "agents",
                format!("failed to resolve team registration: {e:#}"),
            ));
            return out;
        }
    };

    // (label, role-string, description) for master + reviewers.
    let mut members: Vec<(AgentLabel, &'static str, AgentDescription)> = Vec::new();
    members.push((
        registered.master.clone(),
        "master",
        registered.master_desc.clone(),
    ));
    for r in &registered.members {
        use crate::cli::teams_config::RosterRole;
        let role_str = match r.role {
            RosterRole::Commit => "commit reviewer",
            RosterRole::Plan => "plan reviewer",
            RosterRole::Final => "final reviewer",
            RosterRole::Gate => "gate reviewer",
            RosterRole::Standby => "standby",
            RosterRole::Master => "master", // unreachable: master isn't a member
        };
        members.push((r.label.clone(), role_str, r.desc.clone()));
    }

    for (label, role_str, desc) in &members {
        // The EFFECTIVE launch executable on $PATH? — explicit
        // `launch.command` or the tool's bare default. Launch
        // feasibility comes from the ROSTER description alone, so
        // this runs before any config/session early-outs: a
        // freshly added agent never bound is exactly the
        // state where a missing binary should be diagnosed (codex
        // 0c90514/00fc9b4).
        let program = effective_launch_program(desc);
        if super::agent::launch_executable(desc.tool, desc.launch.as_ref(), repo).is_none() {
            let source = if desc.launch.as_ref().is_some_and(|l| l.command.is_some()) {
                "launch.command"
            } else {
                "tool default"
            };
            out.push(CheckResult::warn(
                SECTION,
                format!("agent: {} launch", label.as_str()),
                format!(
                    "`{program}` ({source}) not found on $PATH; \
                     `clank agent start {}` will fail at exec time",
                    label.as_str()
                ),
            ));
        }

        let cfg = match load_agent_config(repo, label) {
            Ok(cfg) => cfg,
            Err(e) => {
                out.push(CheckResult::fail(
                    SECTION,
                    format!("agent: {}", label.as_str()),
                    format!("failed to read its config: {e:#}"),
                ));
                continue;
            }
        };

        let bound = match crate::agent_store::binding(repo, label) {
            Ok(bound) => bound,
            Err(e) => {
                out.push(CheckResult::fail(
                    SECTION,
                    format!("agent: {}", label.as_str()),
                    format!("failed to read its binding: {e:#}"),
                ));
                continue;
            }
        };
        let session_desc = bound
            .as_ref()
            .map(|s| {
                format!(
                    "{} bound to {} ({})",
                    s.tool.as_str(),
                    s.id.as_str(),
                    s.updated_at
                )
            })
            .unwrap_or_else(|| "unbound".to_string());
        // Report the EFFECTIVE auto mode with provenance, via the same
        // resolver `auto status` uses — the raw per-agent field alone
        // reads as "off" when a user-global default is actually driving
        // (grok-first-turn-orchestration).
        let auto_desc =
            match crate::cli::team::resolve_effective_auto_mode_with_source(cfg.as_ref(), home) {
                Ok((auto_mode, clank_core::agent_config::AutoModeSource::PerAgent)) => {
                    format!("{} (per-agent)", auto_mode.as_str())
                }
                Ok((auto_mode, clank_core::agent_config::AutoModeSource::UserDefault)) => {
                    format!("{} (user default; per-agent unset)", auto_mode.as_str())
                }
                Ok((auto_mode, clank_core::agent_config::AutoModeSource::Builtin)) => {
                    format!("{} (builtin default; nothing set)", auto_mode.as_str())
                }
                Err(e) => format!("unknown ({e:#})"),
            };
        let base_msg = format!("auto_mode={auto_desc}, session={session_desc}");
        let agent_check = if bound.is_none() {
            CheckResult::warn(
                SECTION,
                format!("agent: {}", label.as_str()),
                format!(
                    "{base_msg} — registered {role_str} is unbound; \
                     start it with `clank agent start {}`, which binds it",
                    label.as_str()
                ),
            )
        } else {
            CheckResult::ok(SECTION, format!("agent: {}", label.as_str()), base_msg)
        };
        out.push(agent_check);
    }

    // Orphan-skeleton check: walk .clank/agents/ and flag any
    // directory whose label isn't in the registered set.
    if agents_root(repo).is_dir() {
        let registered_labels: std::collections::HashSet<&str> =
            members.iter().map(|(l, _, _)| l.as_str()).collect();
        match crate::agent_store::agent_labels(repo) {
            Ok(dirs) => {
                for skel_label in &dirs {
                    if !registered_labels.contains(skel_label.as_str()) {
                        out.push(CheckResult::warn(
                            SECTION,
                            format!("agent: {}", skel_label.as_str()),
                            format!(
                                "found `.clank/agents/{}/` but `{}` is not in this repo's \
                                 agent roster (orphan state); add it via `clank agent add {}`, or `rm -rf .clank/agents/{}/` to remove it",
                                skel_label.as_str(),
                                skel_label.as_str(),
                                skel_label.as_str(),
                                skel_label.as_str(),
                            ),
                        ));
                    }
                }
            }
            Err(e) => out.push(CheckResult::warn(
                SECTION,
                "agents",
                format!("failed to scan skeleton dirs for orphans: {e:#}"),
            )),
        }
    }

    for (label, _, _) in &members {
        let sources = load_agent_config(repo, label)
            .ok()
            .flatten()
            .map(|c| c.wait_events)
            .unwrap_or_default();
        for problem in sources
            .iter()
            .filter_map(crate::cli::event_interrupt::hint_problem)
        {
            out.push(CheckResult::warn(
                SECTION,
                format!("agent: {label} interruptions"),
                problem,
            ));
        }
        if let Some(message) = crate::agent_store::agent_config_document(repo, label)
            .and_then(|doc| ignored_delivery(&doc))
        {
            out.push(CheckResult::warn(
                SECTION,
                format!("agent: {label} github watches"),
                message,
            ));
        }
    }

    out
}

/// What to say about github watches whose raw config still carries
/// `delivery`, which every watch now ignores. Read from the document
/// because the typed config has no such field to keep it in.
fn ignored_delivery(config: &clank_user_config::Document) -> Option<String> {
    let repos: Vec<String> = config
        .get("wait_events")?
        .as_array()?
        .iter()
        .filter(|s| s.get("kind").and_then(|k| k.as_str()) == Some("github"))
        .filter(|s| s.get("delivery").is_some())
        .map(|s| {
            s.get("repo")
                .and_then(|r| r.as_str())
                .unwrap_or("?")
                .to_string()
        })
        .collect();
    (!repos.is_empty()).then(|| {
        format!(
            "the `delivery` field on the watch of {} is ignored: every github watch polls, \
             every 60s unless `poll_interval` says otherwise. Remove the field.",
            repos.join(", ")
        )
    })
}

/// Probe whether git considers `rel` ignored. If `expect_tracked`,
/// "ignored" is a Warn (means the root gitignore lacks a needed
/// carve-out). The probed path doesn't need to exist on disk —
/// git matches patterns, not files.
/// Classify installed-vs-capable loop-mode drift
/// (claude-asyncrewake-work-loop). Pure; `None` = healthy.
pub(crate) fn claude_mode_drift(installed_async: bool, capable: bool) -> Option<String> {
    match (installed_async, capable) {
        (true, false) => Some(
            "the installed claude Stop hook is asyncrewake but this Claude Code \
             cannot honor asyncRewake — the park would run as a SYNCHRONOUS hook; \
             run `clank setup`"
                .to_string(),
        ),
        (false, true) => Some(
            "this Claude Code supports asyncRewake but the installed Stop hook is \
             the legacy synchronous loop; run `clank setup` to upgrade"
                .to_string(),
        ),
        _ => None,
    }
}

/// The mode check against the LIVE settings + binary. `None` when
/// the settings, a clank Stop hook or the claude binary is absent
/// (other checks cover those).
fn check_claude_loop_mode(settings: &Path, capable: Option<bool>) -> Option<CheckResult> {
    const SECTION: &str = "user";
    let raw = std::fs::read_to_string(settings).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let installed_async = match installed_loop_mode(&v)? {
        Ok(mode) => matches!(mode, Some(crate::cli::LoopModeArg::Asyncrewake)),
        Err(e) => {
            let reason = e.to_string();
            return Some(CheckResult::warn(
                SECTION,
                "claude loop mode",
                format!(
                    "the installed Stop hook's arguments do not parse ({}) — run `clank setup`",
                    reason.lines().next().unwrap_or_default()
                ),
            ));
        }
    };
    let capable = capable?;
    Some(match claude_mode_drift(installed_async, capable) {
        Some(msg) => CheckResult::warn(SECTION, "claude loop mode", msg),
        None => CheckResult::ok(
            SECTION,
            "claude loop mode",
            if installed_async {
                "asyncrewake (matches installed Claude Code)"
            } else {
                "legacy synchronous (matches installed Claude Code)"
            },
        ),
    })
}

/// The `--loop` mode the installed claude Stop hook runs in, read by
/// the parser the hook's own argv goes through, so doctor and the hook
/// cannot disagree about what an entry says. `None` when no clank Stop
/// hook is installed; `Err` when the hook would reject its arguments.
fn installed_loop_mode(
    settings: &serde_json::Value,
) -> Option<Result<Option<crate::cli::LoopModeArg>, clap::Error>> {
    let stop = *crate::cli::setup::clank_hook_entries(settings, "Stop").first()?;
    let args = crate::cli::setup::clank_hook_args(stop)?;
    let argv = ["clank", "stop-hook"]
        .into_iter()
        .map(String::from)
        .chain(args);
    Some(
        <crate::cli::command::Cli as clap::Parser>::try_parse_from(argv).map(|cli| {
            let crate::cli::command::Command::StopHook(args) = cli.command else {
                unreachable!("the argv names the stop-hook subcommand")
            };
            args.loop_mode
        }),
    )
}

/// The executable `clank agent start` will exec for a declaration:
/// explicit `launch.command`, else the tool's bare name. Pure —
/// the $PATH probe stays at the call site.
fn effective_launch_program(desc: &crate::cli::teams_config::AgentDescription) -> String {
    desc.launch
        .as_ref()
        .and_then(|l| l.command.clone())
        .unwrap_or_else(|| desc.tool.as_str().to_string())
}

fn check_gitignore_probe(repo: &Path, rel: &str, expect_tracked: bool) -> CheckResult {
    const SECTION: &str = "repo";
    let ignored_by = crate::git_io::check_ignore(repo, rel);
    if let (true, Some(line)) = (expect_tracked, ignored_by) {
        CheckResult::warn(
            SECTION,
            format!("gitignore probe: {rel}"),
            format!(
                "expected TRACKED but git reports ignored. Add the recommended \
                 carve-out to the root .gitignore. Source: {line}"
            ),
        )
    } else {
        CheckResult::ok(
            SECTION,
            format!("gitignore probe: {rel}"),
            "tracked (as expected)".to_string(),
        )
    }
}

fn check_clank_gitignore(repo: &Path) -> CheckResult {
    use crate::init_facts::{GitignoreState, clank_gitignore_path, classify_clank_gitignore};
    const NAME: &str = ".clank/.gitignore";
    let path = clank_gitignore_path(repo);
    match classify_clank_gitignore(repo) {
        GitignoreState::Canonical => {
            CheckResult::ok("repo", NAME, format!("up to date at {}", path.display()))
        }
        GitignoreState::Missing => CheckResult::warn("repo", NAME, "missing — run `clank init`"),
        GitignoreState::Legacy => {
            CheckResult::warn("repo", NAME, "an older clank body — run `clank init`")
        }
        GitignoreState::Drifted => CheckResult::warn(
            "repo",
            NAME,
            format!(
                "{} is not clank's, so `clank init` refuses to overwrite it; \
                 inspect it, delete it, or reduce it to the managed entries",
                path.display()
            ),
        ),
    }
}

/// `None` outside a git repository, where there is no hook to have.
pub(crate) fn check_post_rewrite_hook(repo: &Path) -> Option<CheckResult> {
    use crate::post_rewrite::{
        Disabled, LEFTHOOK_RECIPE, Recipe, SHELL_STANZA, SlotState, Wiring, wiring,
    };
    const NAME: &str = "post-rewrite hook";
    let slot = crate::git_io::post_rewrite_slot(repo).ok()?;
    let path = slot.path();
    let ok = |message: String| CheckResult::ok("repo", NAME, message);
    let warn = |message: String| CheckResult::warn("repo", NAME, message);
    let owner = match &slot.state {
        SlotState::Linked { target } => format!("a symlink to {}", target.display()),
        SlotState::Managed(manager) => manager.name().to_string(),
        _ => "its owner".to_string(),
    };
    Some(match wiring(&slot) {
        Wiring::Wired => match slot.state {
            SlotState::Clank { current: false } | SlotState::ClankChaining { current: false } => {
                warn(format!(
                    "{} is an older clank hook — run `clank init`",
                    path.display()
                ))
            }
            SlotState::ClankChaining { .. }
                if let Some(defect) = match crate::post_rewrite::chained_defect(&slot) {
                    Ok(defect) => defect.map(|d| d.to_string()),
                    Err(e) => Some(format!("cannot be inspected ({e:#})")),
                } =>
            {
                warn(format!(
                    "{} chains to {}, which {defect}, so the hook it replaced does not run",
                    path.display(),
                    slot.chained_path().display()
                ))
            }
            SlotState::ClankChaining { .. } => ok(format!(
                "installed at {}, chained to {}",
                path.display(),
                slot.chained_path().display()
            )),
            _ => ok(format!("installed at {}", path.display())),
        },
        Wiring::Delegated(by) => ok(format!(
            "delegated: {} runs `clank rewire --from-stdin`",
            by.display()
        )),
        Wiring::Off(Disabled::HooksOff) => warn(
            "core.hooksPath is /dev/null, so git runs no hooks and review feedback \
             will not follow a rebase or amend"
                .to_string(),
        ),
        Wiring::Off(Disabled::NotExecutable) => warn(format!(
            "git will not run {}, which is not executable, so review feedback \
             will not follow a rebase or amend",
            path.display()
        )),
        Wiring::Unwired(Recipe::RunInit) if slot.state == SlotState::Missing => warn(format!(
            "missing at {}, so a rewrite strands review feedback — run `clank init`",
            path.display()
        )),
        Wiring::Unwired(Recipe::RunInit) => warn(format!(
            "{} is not clank's — run `clank init` to chain it behind clank's hook",
            path.display()
        )),
        Wiring::Unwired(Recipe::Shell(file)) => warn(format!(
            "{} belongs to {owner} and does not run rewire; add this to the top of {}:\n{SHELL_STANZA}",
            path.display(),
            file.display()
        )),
        Wiring::Unwired(Recipe::Lefthook(config)) => warn(format!(
            "{} belongs to lefthook and does not run rewire; add this to {}:\n{LEFTHOOK_RECIPE}",
            path.display(),
            config
                .unwrap_or_else(|| slot.top.join("lefthook.yml"))
                .display()
        )),
        Wiring::Unwired(Recipe::LefthookContended {
            config,
            competitors,
        }) => warn(format!(
            "lefthook gives post-rewrite's stdin to one `use_stdin` command only, and in {} \
             {} already takes it, so lefthook cannot share it with clank; put this at the top \
             of that command's script instead:\n{SHELL_STANZA}",
            config.display(),
            competitors
                .iter()
                .map(|c| format!("`{c}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
        Wiring::Unwired(Recipe::LefthookUndetermined { config, why }) => warn(format!(
            "lefthook owns {}, but clank could not establish which post-rewrite commands \
             take stdin from {} ({why}), so it cannot tell whether rewire is wired; lefthook \
             gives the stream to `clank rewire --from-stdin` only when it is the sole \
             `use_stdin` command:\n{LEFTHOOK_RECIPE}",
            path.display(),
            config.display()
        )),
        Wiring::Unwired(Recipe::PreCommit) => warn(format!(
            "{} belongs to pre-commit, which has no supported way to share post-rewrite's \
             stdin with clank, so review feedback will not follow a rebase or amend",
            path.display()
        )),
    })
}

/// The root `.gitignore` should own NO `.clank/` rules under the single-source
/// allow-list — leftovers are redundant and a drift hazard. Warn (don't fail).
fn check_root_has_no_clank_rules(repo: &Path) -> CheckResult {
    const SECTION: &str = "repo";
    const NAME: &str = "root .gitignore";
    let body = match std::fs::read_to_string(repo.join(".gitignore")) {
        Ok(b) => b,
        Err(_) => return CheckResult::ok(SECTION, NAME, "no `.clank/` rules".to_string()),
    };
    let offenders: Vec<String> = body
        .lines()
        .map(str::trim)
        .filter(|l| l.strip_prefix('!').unwrap_or(l).starts_with(".clank/"))
        .map(str::to_string)
        .collect();
    if offenders.is_empty() {
        CheckResult::ok(SECTION, NAME, "no `.clank/` rules".to_string())
    } else {
        CheckResult::warn(
            SECTION,
            NAME,
            format!(
                "redundant `.clank/` rule(s): {} — remove them; `.clank/.gitignore` is the single source of truth",
                offenders.join(", ")
            ),
        )
    }
}

/// Each distinct executable this repo's Claude agents launch, or the bare
/// `claude` outside a team.
fn claude_programs(repo: Option<&Path>) -> std::collections::BTreeSet<String> {
    use crate::agent_env::Ambient;
    let mut programs = std::collections::BTreeSet::new();
    if let Some(repo) = repo
        && let Ok(Some(set)) = crate::agent_store::try_resolve_via_team_with(
            repo,
            crate::agent_env::Process.home().as_deref(),
        )
    {
        let descs = std::iter::once(&set.master_desc).chain(set.members.iter().map(|m| &m.desc));
        for desc in descs.filter(|d| d.tool == clank_core::Tool::Claude) {
            programs.insert(crate::cli::agent::launch_program(
                clank_core::Tool::Claude,
                desc.launch.as_ref(),
            ));
        }
    }
    if programs.is_empty() {
        programs.insert("claude".into());
    }
    programs
}

/// Whether the installed `program` keeps its config where clank's
/// launches believe ([`super::setup::probe_claude_store`]): a mismatch
/// fails, since every start would then come up in a store without clank's
/// hooks; a probe that could not run or showed nothing warns.
pub(crate) fn store_contract_check(program: &str, probe: &super::setup::StoreProbe) -> CheckResult {
    use super::setup::StoreProbe;
    let name = format!("claude store ({program})");
    let said = probe.describe();
    match probe {
        StoreProbe::Verified(_) => CheckResult::ok("user", name, said),
        StoreProbe::Mismatch(_) => CheckResult::fail(
            "user",
            name,
            format!("{said}; agents clank starts would not run in the store it sets up"),
        ),
        StoreProbe::Unavailable(_) | StoreProbe::Inconclusive(_) => {
            CheckResult::warn("user", name, said)
        }
    }
}

async fn user_checks(repo: Option<&Path>) -> Vec<CheckResult> {
    use crate::agent_env::Process;
    use clank_core::Tool;
    let mut profiles = Vec::new();
    let mut out = Vec::new();
    if let Some(repo) = repo
        && let Ok(Some(set)) =
            crate::agent_store::try_resolve_via_team_with(repo, Process.home().as_deref())
    {
        let mut members = vec![(set.master.clone(), set.master_desc.clone())];
        members.extend(
            set.members
                .iter()
                .map(|m| (m.label.clone(), m.desc.clone())),
        );
        for (label, desc) in members {
            let bound = match crate::agent_store::binding(repo, &label) {
                Ok(bound) => bound,
                Err(_) => continue,
            };
            let tool = bound
                .as_ref()
                .map(|s| s.tool)
                .or_else(|| {
                    super::fork::load_fork_spec(repo, &label)
                        .ok()
                        .flatten()
                        .map(|s| s.tool)
                })
                .unwrap_or(desc.tool);
            if tool != Tool::Grok {
                profiles.push((label.to_string(), tool, desc.launch));
            }
        }
    }
    for (tool, _) in super::setup::TOOL_SKILL_DIRS {
        if tool != Tool::Grok && !profiles.iter().any(|(_, selected, _)| *selected == tool) {
            profiles.push(("default".into(), tool, None));
        }
    }
    let Some(cwd) = Process.cwd() else {
        return vec![CheckResult::fail(
            "user",
            "cwd",
            "cannot resolve provider working directory",
        )];
    };
    let mut seen = std::collections::BTreeSet::new();
    for (label, tool, launch) in profiles {
        let key = (
            tool.as_str().to_owned(),
            launch.as_ref().and_then(|l| l.command.clone()),
            launch.as_ref().map(|l| l.args.clone()).unwrap_or_default(),
            launch.as_ref().map(|l| l.env.clone()).unwrap_or_default(),
        );
        if !seen.insert(key) {
            continue;
        }
        out.extend(
            provider_user_checks(
                &label,
                tool,
                launch.as_ref(),
                repo.unwrap_or(&cwd),
                &Process,
            )
            .await,
        );
    }
    out
}

async fn provider_user_checks(
    label: &str,
    tool: clank_core::Tool,
    launch: Option<&clank_core::agent_config::LaunchConfig>,
    repo: &Path,
    ambient: &dyn crate::agent_env::Ambient,
) -> Vec<CheckResult> {
    use clank_core::Tool;
    let mut out = Vec::new();
    let name = format!("{} {label}", tool.as_str());
    let (home, cwd, roots) = match super::setup::provider_launch_paths(repo, tool, launch, ambient)
    {
        Ok(paths) => paths,
        Err(error) => {
            return vec![CheckResult::fail(
                "user",
                format!("{name} profile"),
                format!("{error:#}"),
            )];
        }
    };
    let capable = if tool == Tool::Claude {
        match super::setup::probe_launch_claude(launch, &cwd).await {
            Ok(capable) => Some(capable),
            Err(error) => {
                out.push(CheckResult::warn(
                    "user",
                    format!("{name} capability"),
                    format!("{error:#}"),
                ));
                None
            }
        }
    } else {
        None
    };
    if tool == Tool::OpenCode {
        let support = super::setup::opencode_support(
            super::setup::opencode_executable(launch, repo).as_deref(),
        );
        let message = support.describe();
        out.push(match support {
            super::setup::OpenCodeSupport::Supported(_) => {
                CheckResult::ok("user", "version", message)
            }
            super::setup::OpenCodeSupport::TooOld(_) => {
                CheckResult::fail("user", "version", message)
            }
            super::setup::OpenCodeSupport::Unknown(_) => {
                CheckResult::warn("user", "version", message)
            }
        });
    }
    for root in roots {
        let settings = root.join("settings.json");
        let installed_async = std::fs::read_to_string(&settings)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .and_then(|value| installed_loop_mode(&value))
            .is_some_and(|mode| matches!(mode, Ok(Some(super::LoopModeArg::Asyncrewake))));
        let claude_async = capable.unwrap_or(installed_async);
        for asset in super::setup::provider_asset_inventory(tool, claude_async) {
            let (domain, asset) = super::setup::provider_asset_location(&home, &root, tool, asset);
            out.push(check_setup_asset(
                &domain,
                &asset,
                &super::setup::load_manifest(&domain),
            ));
        }
        let obsolete = root.join("skills/clank/SKILL.md");
        if obsolete.exists() {
            out.push(CheckResult::warn(
                "user",
                "obsolete skill",
                format!(
                    "{} can shadow current role skills; run setup for this profile",
                    obsolete.display()
                ),
            ));
        }
        match tool {
            Tool::Claude | Tool::Codex => {
                let path = if tool == Tool::Claude {
                    settings
                } else {
                    root.join("hooks.json")
                };
                if tool == Tool::Claude
                    && let Some(check) = check_claude_loop_mode(&path, capable)
                {
                    out.push(check);
                }
                out.push(check_hook_entry(
                    &path,
                    tool.as_str(),
                    &path.display().to_string(),
                ));
                out.push(check_session_start(
                    &path,
                    tool.as_str(),
                    &format!("{} SessionStart", path.display()),
                ));
                if tool == Tool::Claude && claude_async {
                    out.push(check_post_compact(
                        &path,
                        &format!("{} PostCompact", path.display()),
                    ));
                    for event in ["SubagentStop", "SubagentStart"] {
                        out.push(check_subagent(
                            &path,
                            event,
                            &format!("{} {event}", path.display()),
                        ));
                    }
                }
                if tool == Tool::Codex {
                    let path = root.join("rules/default.rules");
                    out.push(check_codex_rule(&path, &path.display().to_string()));
                }
            }
            Tool::Agy => out.push(check_agy_rule(&super::agy_setup::settings_path(&root))),
            _ => {}
        }
    }
    for check in &mut out {
        check.name = format!("{name}: {}", check.name);
    }
    out
}

/// Check that codex's command-rules file contains a bare `clank`
/// allow rule. Warn if missing — without it, codex sessions
/// prompt the user to continue each `clank <subcommand>`
/// invocation it sees for the first time.
fn check_codex_rule(path: &Path, display: &str) -> CheckResult {
    const SECTION: &str = "user";
    let body = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return CheckResult::warn(
                SECTION,
                display,
                "missing — run `clank setup` to add the `clank` allow rule \
                 (without it, codex prompts to continue every new clank subcommand)"
                    .to_string(),
            );
        }
        Err(e) => return CheckResult::fail(SECTION, display, format!("read failed: {e}")),
    };
    for line in body.lines() {
        if !line.contains(r#"pattern=["clank"]"#) {
            continue;
        }
        if line.contains(r#"decision="allow""#) {
            return CheckResult::ok(SECTION, display, "`clank` allow rule present");
        }
        if line.contains(r#"decision="deny""#) {
            return CheckResult::warn(
                SECTION,
                display,
                format!(
                    "`clank` is DENIED at line `{}` — remove or change it then run `clank setup`",
                    line.trim()
                ),
            );
        }
    }
    CheckResult::warn(
        SECTION,
        display,
        "`clank` allow rule missing — run `clank setup` to add it".to_string(),
    )
}

/// Check that agy's settings allow every `clank` command. Warn if not:
/// without the rule agy asks before each clank command it runs, and in
/// Auto mode its own review decides whether to.
fn check_agy_rule(path: &Path) -> CheckResult {
    const SECTION: &str = "user";
    let display = path.display().to_string();
    match super::agy_setup::rule_ready(path) {
        Ok(true) => CheckResult::ok(
            SECTION,
            &display,
            format!("`{}` present", super::agy_setup::ALLOW_RULE),
        ),
        Ok(false) => CheckResult::warn(
            SECTION,
            &display,
            format!(
                "`{}` missing — run `clank setup` to add it, then restart agy agents \
                 (agy reads it at launch)",
                super::agy_setup::ALLOW_RULE
            ),
        ),
        Err(e) => CheckResult::warn(SECTION, &display, format!("{e:#}")),
    }
}

/// One inventory asset's report row. Stale canonical mode and old
/// setup versions are NOT arbitrary drift — plain `clank setup` fixes
/// both without `--force`, and the report must say so, or the user
/// learns to reach for the flag the drift guard needs (codex 1483318;
/// setup-overwrites-its-own-old-versions).
fn check_setup_asset(
    home: &Path,
    asset: &crate::cli::setup::OwnedAsset,
    setup_manifest: &crate::cli::setup::SetupManifest,
) -> CheckResult {
    const SECTION: &str = "user";
    let path = home.join(&asset.rel);
    let display = path.display().to_string();
    if let Ok(existing) = std::fs::read_to_string(&path) {
        match crate::cli::setup::classify_asset_state(
            &existing,
            &asset.expected,
            &asset.canonical_alternates,
            setup_manifest.get(&asset.rel).map(String::as_str),
        ) {
            crate::cli::setup::AssetState::ModeAlternate => {
                return CheckResult::warn(
                    SECTION,
                    display.clone(),
                    format!(
                        "{display} is the canonical skill from the OTHER claude loop \
                         mode; run `clank setup` (no --force needed) to migrate"
                    ),
                );
            }
            // Doctor's "old" must mean setup overwrites it — plain
            // `clank setup` upgrades without --force. Only content
            // setup has no record of is drift that needs it.
            crate::cli::setup::AssetState::OldSetup => {
                return CheckResult::warn(
                    SECTION,
                    display.clone(),
                    format!(
                        "{display} is an old setup version; run `clank setup` \
                         (no --force needed) to upgrade"
                    ),
                );
            }
            _ => {}
        }
    }
    check_skill_file(&path, &asset.expected, &display)
}

fn check_skill_file(path: &Path, expected: &str, display: &str) -> CheckResult {
    const SECTION: &str = "user";
    match std::fs::read_to_string(path) {
        Ok(s) if s == expected => CheckResult::ok(SECTION, display, "matches embedded content"),
        Ok(_) => CheckResult::warn(
            SECTION,
            display,
            "drifted from embedded content — run `clank setup --force` to refresh".to_string(),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            CheckResult::warn(SECTION, display, "missing — run `clank setup`".to_string())
        }
        Err(e) => CheckResult::fail(SECTION, display, format!("read failed: {e}")),
    }
}

fn check_hook_entry(path: &Path, tool: &str, display: &str) -> CheckResult {
    check_clank_hook(
        path,
        "Stop",
        tool,
        display,
        format!("no clank Stop hook in {tool} config — run `clank setup`"),
    )
}

/// The SessionStart companion is what binds a launched session and
/// rebinds it after `/clear`; without it a cleared session silently
/// stops being driven, and a launched one is never bound at all
/// (a-session-binds-itself-at-start). Mode-independent, both tools.
fn check_session_start(path: &Path, tool: &str, display: &str) -> CheckResult {
    check_clank_hook(
        path,
        "SessionStart",
        tool,
        display,
        format!(
            "no clank SessionStart hook in {tool} config: a {tool} session clank launches \
             is not bound, and one that runs `/clear` stops being tracked — run `clank setup`"
        ),
    )
}

/// Claude's compaction ends the asyncrewake Stop's park, idle compaction
/// included; without this companion nothing arms it again.
fn check_post_compact(path: &Path, display: &str) -> CheckResult {
    check_clank_hook(
        path,
        "PostCompact",
        "claude",
        display,
        "no clank PostCompact hook in claude config: a compaction leaves the agent with no \
         wait, so work reaches it only by a nudge — run `clank setup`"
            .to_string(),
    )
}

/// Without these a declared subagent that waits on work it started reads
/// as finished the moment it leaves Claude's task listing.
fn check_subagent(path: &Path, event: &str, display: &str) -> CheckResult {
    check_clank_hook(
        path,
        event,
        "claude",
        display,
        format!(
            "no clank {event} hook in claude config: a subagent you `clank attend` stops being \
             attended when it waits on background work of its own — run `clank setup`"
        ),
    )
}

/// Exactly one clank entry under `event` is healthy. More than one
/// is not: each runs on every event, and setup collapses them.
fn check_clank_hook(
    path: &Path,
    event: &str,
    tool: &str,
    display: &str,
    missing: String,
) -> CheckResult {
    const SECTION: &str = "user";
    let body = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return CheckResult::warn(SECTION, display, "missing — run `clank setup`".to_string());
        }
        Err(e) => return CheckResult::fail(SECTION, display, format!("read failed: {e}")),
    };
    let v: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => return CheckResult::fail(SECTION, display, format!("parse failed: {e}")),
    };
    match crate::cli::setup::clank_hook_entries(&v, event).len() {
        0 => CheckResult::warn(SECTION, display, missing),
        1 => CheckResult::ok(SECTION, display, format!("{tool} {event} hook installed")),
        n => CheckResult::warn(
            SECTION,
            display,
            format!(
                "{n} clank {event} entries in {tool} config: each runs on every {event} — \
                 run `clank setup` to collapse them to one"
            ),
        ),
    }
}

fn session_checks(repo: Option<&Path>, env: &dyn Ambient) -> Vec<CheckResult> {
    const SECTION: &str = "session";
    let mut out = Vec::<CheckResult>::new();

    let explicit = match explicit_label_in(env) {
        Ok(e) => e,
        Err(e) => {
            out.push(CheckResult::warn(
                SECTION,
                "CLANK_AGENT",
                format!("invalid override: {e}"),
            ));
            None
        }
    };
    if let Some(label) = &explicit {
        out.push(CheckResult::ok(
            SECTION,
            "CLANK_AGENT",
            format!(
                "set to `{}`: names you only outside an agent session; inside one, \
                 the session's binding does",
                label.as_str()
            ),
        ));
    }

    // Session-env errors Warn here; the identity check below, through
    // the same resolver every command uses, is the verdict on them.
    let detected: Option<(clank_core::Tool, clank_core::ids::SessionId)> =
        match detect_session_in(env) {
            Ok(d) => {
                match &d {
                    Some((tool, session_id)) => out.push(CheckResult::ok(
                        SECTION,
                        "env",
                        format!(
                            "running inside {} (session {})",
                            tool.as_str(),
                            session_id.as_str()
                        ),
                    )),
                    None => out.push(CheckResult::ok(
                        SECTION,
                        "env",
                        format!(
                            "not running inside an agent (no {})",
                            crate::agent_env::SESSION_VARS
                                .map(|(var, _)| var)
                                .join(" / ")
                        ),
                    )),
                }
                d
            }
            Err(e) => {
                out.push(CheckResult::warn(
                    SECTION,
                    "env",
                    format!("session env unparseable: {e}"),
                ));
                None
            }
        };

    let Some(repo) = repo else {
        out.push(CheckResult::warn(
            SECTION,
            "identity",
            "not in a clank repo — can't resolve identity".to_string(),
        ));
        return out;
    };

    // The SAME resolver `clank wait` / `clank auto` use, so doctor
    // never disagrees with what those commands would do.
    let resolved = match resolve_identity_in(repo, env) {
        Ok(label) => label,
        Err(e) => {
            out.push(CheckResult::fail(SECTION, "identity", format!("{e:#}")));
            return out;
        }
    };
    let source = describe_identity_source(repo, &resolved, &detected, &explicit);
    out.push(CheckResult::ok(SECTION, "identity", source));

    // Inferred role from the roster resolver. The shared best-effort
    // formatter distinguishes a missing master from this identity having
    // been removed from an otherwise valid roster.
    let role = crate::agent_store::role_status_text(repo, &resolved);
    out.push(CheckResult::ok(
        SECTION,
        "role",
        format!("inferred role: {role}"),
    ));

    out
}

/// Describe WHERE the resolver got the label: the CLANK_AGENT
/// override outside a session, or the session's binding. Pure
/// diagnostic — the resolved label itself is the authoritative
/// answer.
fn describe_identity_source(
    repo: &Path,
    resolved: &clank_core::ids::AgentLabel,
    detected: &Option<(clank_core::vocab::Tool, clank_core::ids::SessionId)>,
    explicit: &Option<clank_core::ids::AgentLabel>,
) -> String {
    if detected.is_none()
        && let Some(label) = explicit
        && label == resolved
    {
        return format!(
            "resolved to `{}` via CLANK_AGENT override",
            resolved.as_str()
        );
    }
    if let Some((tool, sid)) = detected {
        let bound = crate::agent_store::binding(repo, resolved)
            .ok()
            .flatten()
            .filter(|s| &s.id == sid && s.tool == *tool);
        if let Some(session) = bound {
            return format!(
                "resolved to `{}` via session binding (last bound {})",
                resolved.as_str(),
                session.updated_at
            );
        }
    }
    format!("resolved to `{}` (source unknown)", resolved.as_str())
}

/// `clank doctor --json` row (one per check). Borrows from a
/// [`CheckResult`]; `status` is the lowercase wire string via
/// `CheckStatus`'s rename_all (typed-json-not-json-macro).
#[derive(serde::Serialize)]
struct CheckJson<'a> {
    section: &'a str,
    name: &'a str,
    status: CheckStatus,
    message: &'a str,
}

/// Serialize checks to the `--json` wire array (one object per
/// check). `pub` so in-process callers (tests) assert on the
/// exact shape `clank doctor --json` emits without a spawn.
/// Plan: dogfood-init-setup-in-tests (Phase B).
pub fn checks_to_json(results: &[CheckResult]) -> serde_json::Value {
    let payload: Vec<CheckJson> = results
        .iter()
        .map(|r| CheckJson {
            section: r.section,
            name: &r.name,
            status: r.status,
            message: &r.message,
        })
        .collect();
    serde_json::to_value(payload).expect("serialize doctor checks")
}

fn render(results: &[CheckResult], json: bool) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string(&checks_to_json(results))?);
        return Ok(());
    }

    let mut current_section: Option<&str> = None;
    for r in results {
        if Some(r.section) != current_section {
            println!("\n[{}]", r.section);
            current_section = Some(r.section);
        }
        let tag = match r.status {
            CheckStatus::Ok => "OK   ",
            CheckStatus::Warn => "WARN ",
            CheckStatus::Fail => "FAIL ",
        };
        println!("  {tag}{}: {}", r.name, r.message);
    }
    Ok(())
}

/// How long after OpenCode settles a turn the plugin's report of it may
/// still be in flight: reports are chained per session, and each is a
/// process start and a monitor round trip.
const REPORT_GRACE_SECS: u64 = 120;

/// Whether clank's plugin is reporting each OpenCode-bound agent's turns.
fn opencode_plugin_checks(
    repo: &Path,
    home: Option<&Path>,
    settle: &dyn Fn(Option<&LaunchConfig>, &str) -> Stored,
    now: u64,
) -> Vec<CheckResult> {
    let Ok(Some(set)) = crate::agent_store::try_resolve_via_team_with(repo, home) else {
        return Vec::new();
    };
    std::iter::once((set.master.clone(), set.master_desc.launch.clone()))
        .chain(
            set.members
                .iter()
                .map(|m| (m.label.clone(), m.desc.launch.clone())),
        )
        .filter_map(|(label, launch)| {
            let session = crate::agent_store::binding(repo, &label).ok().flatten()?;
            (session.tool == clank_core::Tool::OpenCode).then(|| {
                let reports =
                    crate::cli::recovery::observed_path(&agents_root(repo).join(label.as_str()));
                opencode_plugin_check(
                    &label,
                    &session,
                    &reports,
                    &settle(launch.as_ref(), session.id.as_str()),
                    now,
                )
            })
        })
        .collect()
}

/// Whether each OpenCode agent's launch, as a start from here would compose
/// it, keeps OpenCode from unloading clank's plugin from an idle location.
/// It speaks for the launch, not for a server already running.
fn opencode_idle_unload_checks(repo: &Path, home: Option<&Path>) -> Vec<CheckResult> {
    let Ok(Some(set)) = crate::agent_store::try_resolve_via_team_with(repo, home) else {
        return Vec::new();
    };
    std::iter::once((set.master.clone(), set.master_desc.clone()))
        .chain(
            set.members
                .iter()
                .map(|m| (m.label.clone(), m.desc.clone())),
        )
        .filter(|(label, desc)| {
            let bound = crate::agent_store::binding(repo, label).ok().flatten();
            bound.map_or(desc.tool, |s| s.tool) == clank_core::Tool::OpenCode
        })
        .map(|(label, desc)| {
            let launch = desc.launch.as_ref();
            let backend = crate::cli::agent::opencode_backend(repo, launch);
            let (unload, says) =
                crate::cli::opencode_launch::describe(&backend.env, &backend.server);
            let name = format!("agent: {} opencode idle unload", label.as_str());
            match unload {
                crate::cli::opencode_launch::IdleUnload::Disabled => {
                    CheckResult::ok("repo", name, says)
                }
                _ => CheckResult::warn("repo", name, says),
            }
        })
        .collect()
}

/// The latest time clank's plugin reported a turn of `session` under its
/// current binding. A report from before `bound` is an older binding's and
/// says nothing about whether the plugin is loaded now.
fn latest_report(reports: &Path, session: &str, bound: u64) -> Option<u64> {
    let (_, lines) = crate::cli::web::transcript::Tail::open(reports, 1024 * 1024).ok()?;
    lines
        .iter()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(&l.text).ok())
        .filter(|v| v.get("session").and_then(|s| s.as_str()) == Some(session))
        .filter_map(|v| v.get("at")?.as_u64())
        .filter(|at| *at >= bound)
        .max()
}

/// Whether the plugin has reported `session`'s latest settled turn, as of
/// `now`. A turn OpenCode settled is reported once a report for the
/// session is at or after the settle; until [`REPORT_GRACE_SECS`] after
/// the settle, an unreported one may still be in flight.
fn opencode_plugin_check(
    label: &AgentLabel,
    session: &clank_core::agent_config::Session,
    reports: &Path,
    settle: &Stored,
    now: u64,
) -> CheckResult {
    const SECTION: &str = "repo";
    let name = format!("agent: {} opencode plugin", label.as_str());
    let id = session.id.as_str();
    let bound = time::OffsetDateTime::parse(
        &session.updated_at,
        &time::format_description::well_known::Rfc3339,
    )
    .map(|t| t.unix_timestamp().max(0) as u64)
    .unwrap_or(0);
    let fix = "OpenCode most likely did not load clank's plugin (its log names \
               `plugin/clank.js` in a `failed to load plugin` line). Run `clank setup` \
               and restart OpenCode; the plugin needs OpenCode 2.x";
    let reported = latest_report(reports, id, bound);
    let healthy = |at: u64| {
        CheckResult::ok(
            SECTION,
            name.clone(),
            format!("the plugin is reporting session {id}'s turns (latest at {at})"),
        )
    };
    let unreported = match settle {
        Stored::At { unix_secs, outcome }
            if *unix_secs > bound && reported.is_none_or(|r| r < *unix_secs) =>
        {
            Some((*unix_secs, outcome.as_str()))
        }
        _ => None,
    };
    match (unreported, reported, settle) {
        (_, _, Stored::Missing) => CheckResult::warn(
            SECTION,
            name,
            format!(
                "the binding names session {id}, which OpenCode's store does not have, so \
                 nothing runs in it. `clank agent start {label}` replaces it with a session \
                 OpenCode has"
            ),
        ),
        (Some((at, outcome)), _, _) if now < at + REPORT_GRACE_SECS => CheckResult::ok(
            SECTION,
            name,
            format!(
                "session {id} finished a turn at {at} ({outcome}); its report may still be \
                 on its way"
            ),
        ),
        (Some((at, outcome)), Some(last), _) => CheckResult::warn(
            SECTION,
            name,
            format!(
                "OpenCode finished a turn of session {id} at {at} ({outcome}), after the \
                 plugin's last report at {last}, and the plugin has not reported it. {fix}"
            ),
        ),
        (Some((at, outcome)), None, _) => CheckResult::warn(
            SECTION,
            name,
            format!(
                "session {id} finished a turn at {at} ({outcome}) since it was bound at \
                 {bound}, but the plugin has never reported one under this binding. {fix}"
            ),
        ),
        (None, Some(last), _) => healthy(last),
        (None, None, Stored::Unknown(why)) => CheckResult::warn(
            SECTION,
            name,
            format!(
                "no turn of session {id} has been reported, and whether it has finished one \
                 since it was bound cannot be read ({why}). If it has, {fix}"
            ),
        ),
        (None, None, _) => CheckResult::ok(
            SECTION,
            name,
            format!(
                "no report yet: session {id} has not finished a turn since it was bound; \
                 the plugin reports each turn as it ends"
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    /// Doctor reports agy's `clank` rule present, missing, or refused by a
    /// restriction the person wrote, naming it.
    #[test]
    fn the_agy_rule_check_reports_each_state() {
        use super::{CheckStatus, check_agy_rule};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(check_agy_rule(&path).status, CheckStatus::Warn);
        std::fs::write(&path, r#"{"permissions":{"allow":["command(clank)"]}}"#).unwrap();
        assert_eq!(check_agy_rule(&path).status, CheckStatus::Ok);
        std::fs::write(
            &path,
            r#"{"permissions":{"allow":["command(clank)"],"deny":["command(clank send)"]}}"#,
        )
        .unwrap();
        let refused = check_agy_rule(&path);
        assert_eq!(refused.status, CheckStatus::Warn);
        assert!(
            refused.message.contains("command(clank send)"),
            "{}",
            refused.message
        );
    }

    mod opencode_plugin {
        use super::super::{CheckStatus, Stored, opencode_plugin_check};

        const SID: &str = "ses_0bound00000000000000000";
        const BOUND: u64 = 1_793_064_908;

        fn session() -> clank_core::agent_config::Session {
            clank_core::agent_config::Session {
                id: clank_core::ids::SessionId::parse(SID).unwrap(),
                tool: clank_core::Tool::OpenCode,
                updated_at: "2026-10-27T01:35:08Z".into(),
                transcript: None,
            }
        }

        fn check(reports: &[(&str, u64)], settle: Stored, now: u64) -> (CheckStatus, String) {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("turns.jsonl");
            let body: String = reports
                .iter()
                .map(|(s, at)| format!("{{\"session\":\"{s}\",\"turn\":\"completed\",\"id\":\"msg_1\",\"at\":{at}}}\n"))
                .collect();
            std::fs::write(&path, body).unwrap();
            let label = clank_core::ids::AgentLabel::parse("qwen").unwrap();
            let r = opencode_plugin_check(&label, &session(), &path, &settle, now);
            (r.status, r.message)
        }

        fn at(secs: u64) -> Stored {
            Stored::At {
                unix_secs: secs,
                outcome: "succeeded".into(),
            }
        }

        const LATER: u64 = BOUND + 100_000;

        #[test]
        fn a_session_whose_turns_are_reported_is_healthy() {
            let (status, msg) = check(&[(SID, BOUND + 50)], at(BOUND + 49), LATER);
            assert_eq!(status, CheckStatus::Ok, "{msg}");
            assert!(msg.contains("is reporting"), "{msg}");
        }

        #[test]
        fn a_session_that_has_not_finished_a_turn_since_binding_is_not_yet_reported() {
            for settle in [Stored::Never, at(BOUND - 1)] {
                let (status, msg) = check(&[], settle, LATER);
                assert_eq!(status, CheckStatus::Ok, "{msg}");
                assert!(msg.starts_with("no report yet"), "{msg}");
                assert!(
                    !msg.contains("did not load"),
                    "a fresh session is not a failure: {msg}"
                );
            }
        }

        #[test]
        fn a_finished_turn_never_reported_is_expected_but_missing_once_its_grace_is_over() {
            let other = "ses_0other0000000000000000";
            let settled = BOUND + 526;
            let (status, msg) = check(&[(other, BOUND + 500)], at(settled), settled + 121);
            assert_eq!(status, CheckStatus::Warn, "{msg}");
            assert!(msg.contains("never reported"), "{msg}");
            assert!(msg.contains("clank setup"), "{msg}");
            let (status, msg) = check(&[], at(settled), settled + 60);
            assert_eq!(
                status,
                CheckStatus::Ok,
                "a first report may still be in flight: {msg}"
            );
            assert!(msg.contains("may still be"), "{msg}");
        }

        #[test]
        fn reports_that_stopped_before_a_later_turn_are_missing_once_its_grace_is_over() {
            let settled = BOUND + 70;
            let (status, msg) = check(&[(SID, BOUND + 10)], at(settled), settled + 200);
            assert_eq!(
                status,
                CheckStatus::Warn,
                "a short turn long past its grace: {msg}"
            );
            assert!(msg.contains("after the plugin's last report"), "{msg}");
            let (status, msg) = check(&[(SID, BOUND + 10)], at(settled), settled + 10);
            assert_eq!(status, CheckStatus::Ok, "a report still in flight: {msg}");
        }

        #[test]
        fn a_long_turn_that_just_ended_is_within_its_grace() {
            let now = LATER;
            let (status, msg) = check(&[(SID, now - 600)], at(now), now);
            assert_eq!(status, CheckStatus::Ok, "{msg}");
            assert!(!msg.contains("did not load"), "{msg}");
        }

        #[test]
        fn a_report_from_before_the_binding_is_not_evidence_for_it() {
            let (status, msg) = check(&[(SID, BOUND - 100)], Stored::Never, LATER);
            assert_eq!(status, CheckStatus::Ok, "{msg}");
            assert!(msg.starts_with("no report yet"), "{msg}");
            let (status, msg) = check(&[(SID, BOUND - 100)], at(BOUND + 10), LATER);
            assert_eq!(status, CheckStatus::Warn, "{msg}");
            assert!(
                msg.contains("never reported one under this binding"),
                "{msg}"
            );
        }

        #[test]
        fn an_unreadable_store_says_it_cannot_tell() {
            let (status, msg) = check(
                &[],
                Stored::Unknown("sqlite3 is not available".into()),
                LATER,
            );
            assert_eq!(status, CheckStatus::Warn, "{msg}");
            assert!(
                msg.contains("cannot be read (sqlite3 is not available)"),
                "{msg}"
            );
        }

        /// The kimi incident: the plugin loaded, but the bound session was
        /// never created, so no turn of it could be reported.
        #[test]
        fn a_session_the_store_lacks_is_named_as_missing_not_as_a_plugin_fault() {
            for reports in [&[][..], &[(SID, BOUND + 50)]] {
                let (status, msg) = check(reports, Stored::Missing, LATER);
                assert_eq!(status, CheckStatus::Warn, "{msg}");
                assert!(
                    msg.contains("OpenCode's store does not have")
                        && msg.contains("`clank agent start qwen` replaces it"),
                    "{msg}"
                );
                assert!(
                    !msg.contains("plugin") && !msg.contains("clank setup"),
                    "{msg}"
                );
            }
        }
    }

    struct Installed(Vec<(clank_core::Tool, Result<Option<String>, String>)>);

    impl InstalledVersion for Installed {
        fn of(&self, tool: clank_core::Tool) -> Result<Option<String>, String> {
            self.0
                .iter()
                .find(|(t, _)| *t == tool)
                .map(|(_, v)| v.clone())
                .unwrap_or(Ok(None))
        }
    }

    /// Doctor names every recorded payload whose version is not the
    /// installed one, says nothing of a harness that is not installed, and
    /// asks nothing of one with nothing recorded.
    #[test]
    fn fixture_drift_names_the_payloads_to_re_record() {
        use clank_core::Tool;
        let manifest = clank_core::harness::of(Tool::Claude).manifest().unwrap();
        let installed = "2.1.999".to_string();
        assert!(manifest.recorded.iter().all(|r| r.version != installed));
        let checks = fixture_drift(&Installed(vec![(
            Tool::Claude,
            Ok(Some(installed.clone())),
        )]));
        let [claude] = checks.as_slice() else {
            panic!("{checks:#?}")
        };
        assert_eq!(claude.name, "claude");
        assert!(matches!(claude.status, CheckStatus::Warn), "{claude:?}");
        assert!(claude.message.starts_with(&installed), "{claude:?}");
        for r in &manifest.recorded {
            assert!(
                claude
                    .message
                    .contains(&format!("{} ({})", r.file, r.version)),
                "{} is not named: {claude:?}",
                r.file
            );
        }
        assert!(
            fixture_drift(&Installed(vec![])).is_empty(),
            "nothing installed"
        );
        let unrecorded = fixture_drift(&Installed(
            [Tool::Grok, Tool::OpenCode]
                .into_iter()
                .map(|t| (t, Ok(Some("9.9.9".to_string()))))
                .collect(),
        ));
        assert!(unrecorded.is_empty(), "{unrecorded:#?}");
        let unreadable = fixture_drift(&Installed(vec![(Tool::Codex, Err("no".into()))]));
        assert!(
            matches!(unreadable.as_slice(), [c] if matches!(c.status, CheckStatus::Warn)),
            "{unreadable:#?}"
        );
    }

    #[test]
    fn claude_mode_drift_matrix() {
        // Both drift directions warn; matched modes are healthy; a
        // missing SessionStart companion under async is drift too.
        assert!(super::claude_mode_drift(true, true).is_none());
        assert!(super::claude_mode_drift(false, false).is_none());
        let stale_async = super::claude_mode_drift(true, false).unwrap();
        assert!(stale_async.contains("SYNCHRONOUS"), "{stale_async}");
        let stale_legacy = super::claude_mode_drift(false, true).unwrap();
        assert!(stale_legacy.contains("upgrade"), "{stale_legacy}");
        // The SessionStart companion is not a MODE question any more:
        // its own check wants it in every mode, for both tools.
    }

    #[test]
    fn effective_launch_program_prefers_command_then_tool_default() {
        // The $PATH probe checks THIS resolution — an opencode agent
        // with no launch block must resolve to the bare `opencode`
        // (previously the default case was never checked at all).
        use crate::cli::teams_config::AgentDescription;
        use clank_core::vocab::Tool;
        let desc = AgentDescription {
            tool: Tool::OpenCode,
            launch: None,
            initial_prompt: None,
        };
        assert_eq!(super::effective_launch_program(&desc), "opencode");
        let desc = AgentDescription {
            tool: Tool::OpenCode,
            launch: Some(clank_core::agent_config::LaunchConfig {
                command: Some("my-opencode-wrapper".into()),
                ..Default::default()
            }),
            initial_prompt: None,
        };
        assert_eq!(
            super::effective_launch_program(&desc),
            "my-opencode-wrapper"
        );
    }

    use super::*;

    #[tokio::test]
    async fn custom_codex_doctor_uses_launch_home_relative_root_and_stays_read_only() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().join("cwd");
        std::fs::create_dir(&cwd).unwrap();
        let calling_home = temp.path().join("caller");
        let home = temp.path().join("selected-home");
        let root = temp.path().join("profile");
        super::super::setup::install_provider(
            &home,
            clank_core::Tool::Codex,
            &root,
            false,
            false,
            false,
            &mut vec![],
        )
        .unwrap();
        let launch = clank_core::agent_config::LaunchConfig {
            env: std::collections::BTreeMap::from([
                ("HOME".into(), home.to_string_lossy().into()),
                ("CODEX_HOME".into(), "profile".into()),
            ]),
            ..Default::default()
        };
        let ambient = crate::agent_env::Stated::default().at(&calling_home, &cwd);
        let hooks = root.join("hooks.json");
        let before = std::fs::read(&hooks).unwrap();
        let rows = provider_user_checks(
            "selected",
            clank_core::Tool::Codex,
            Some(&launch),
            temp.path(),
            &ambient,
        )
        .await;
        assert!(rows.iter().all(|r| r.status == CheckStatus::Ok), "{rows:?}");
        assert!(
            rows.iter()
                .any(|r| r.name.contains(&hooks.display().to_string()))
        );
        assert_eq!(std::fs::read(&hooks).unwrap(), before);
        assert!(!calling_home.exists());
        assert!(!home.join(".codex").exists());
    }

    /// Doctor fails a mismatched store belief and only warns of a probe
    /// that could not run or showed nothing.
    #[test]
    fn doctor_fails_a_mismatched_store_belief() {
        use super::super::setup::StoreProbe;
        let status = |probe: StoreProbe| store_contract_check("claude", &probe).status;
        assert_eq!(status(StoreProbe::Verified("held".into())), CheckStatus::Ok);
        let mismatch = store_contract_check(
            "claude",
            &StoreProbe::Mismatch("with CLAUDE_CONFIG_DIR set it wrote HOME/.claude".into()),
        );
        assert_eq!(mismatch.status, CheckStatus::Fail);
        assert!(mismatch.message.contains("HOME/.claude"), "{mismatch:?}");
        assert_eq!(
            status(StoreProbe::Unavailable("no claude".into())),
            CheckStatus::Warn
        );
        assert_eq!(
            status(StoreProbe::Inconclusive("nothing".into())),
            CheckStatus::Warn
        );
    }

    #[tokio::test]
    async fn claude_doctor_probes_selected_executable_and_checks_selected_mode() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let root = temp.path().join("profile");
        let command = temp.path().join("claude-stub");
        let calls = temp.path().join("calls");
        std::fs::write(
            &command,
            "#!/bin/sh\necho selected >> \"$CALLS\"\necho '2.1.223 (Claude Code)'\n",
        )
        .unwrap();
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o700)).unwrap();
        super::super::setup::install_provider(
            &home,
            clank_core::Tool::Claude,
            &root,
            true,
            false,
            false,
            &mut vec![],
        )
        .unwrap();
        let launch = clank_core::agent_config::LaunchConfig {
            command: Some(command.to_string_lossy().into()),
            args: vec!["--profile".into(), "selected".into()],
            env: std::collections::BTreeMap::from([
                ("HOME".into(), home.to_string_lossy().into()),
                ("CLAUDE_CONFIG_DIR".into(), root.to_string_lossy().into()),
                ("CALLS".into(), calls.to_string_lossy().into()),
            ]),
            ..Default::default()
        };
        let ambient = crate::agent_env::Stated::default().at(&home, temp.path());
        let rows = provider_user_checks(
            "selected",
            clank_core::Tool::Claude,
            Some(&launch),
            temp.path(),
            &ambient,
        )
        .await;
        assert!(rows.iter().all(|r| r.status == CheckStatus::Ok), "{rows:?}");
        assert_eq!(std::fs::read_to_string(calls).unwrap(), "selected\n");
        assert!(!home.join(".claude").exists());

        let settings = root.join("settings.json");
        let mut value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        value["hooks"]
            .as_object_mut()
            .unwrap()
            .remove("PostCompact")
            .expect("setup installed a PostCompact hook");
        std::fs::write(&settings, value.to_string()).unwrap();
        let rows = provider_user_checks(
            "selected",
            clank_core::Tool::Claude,
            Some(&launch),
            temp.path(),
            &ambient,
        )
        .await;
        let missing: Vec<_> = rows
            .iter()
            .filter(|r| r.status != CheckStatus::Ok)
            .collect();
        assert!(
            matches!(missing.as_slice(), [row] if row.name.ends_with("PostCompact")
                && row.message.contains("no clank PostCompact hook")),
            "{rows:?}"
        );

        for event in ["SubagentStop", "SubagentStart"] {
            value["hooks"]
                .as_object_mut()
                .unwrap()
                .remove(event)
                .unwrap_or_else(|| panic!("setup installed a {event} hook"));
        }
        std::fs::write(&settings, value.to_string()).unwrap();
        let rows = provider_user_checks(
            "selected",
            clank_core::Tool::Claude,
            Some(&launch),
            temp.path(),
            &ambient,
        )
        .await;
        let missing: Vec<&str> = rows
            .iter()
            .filter(|r| r.status != CheckStatus::Ok && r.message.contains("clank attend"))
            .map(|r| r.name.rsplit(' ').next().unwrap())
            .collect();
        assert_eq!(missing, ["SubagentStop", "SubagentStart"], "{rows:?}");
    }

    #[tokio::test]
    async fn opencode_doctor_checks_the_selected_profiles_opencode_version() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        for (version, status) in [("1.18.11", CheckStatus::Fail), ("2.1.4", CheckStatus::Ok)] {
            let bin = temp
                .path()
                .join(format!("Cellar/opencode/{version}/bin/opencode"));
            std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
            std::fs::write(&bin, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            let launch = clank_core::agent_config::LaunchConfig {
                command: Some(bin.to_string_lossy().into()),
                env: std::collections::BTreeMap::from([(
                    "HOME".into(),
                    home.to_string_lossy().into(),
                )]),
                ..Default::default()
            };
            let ambient = crate::agent_env::Stated::default().at(&home, temp.path());
            let rows = provider_user_checks(
                "selected",
                clank_core::Tool::OpenCode,
                Some(&launch),
                temp.path(),
                &ambient,
            )
            .await;
            let row = rows
                .iter()
                .find(|r| r.name == "opencode selected: version")
                .unwrap_or_else(|| {
                    panic!(
                        "no version row: {:?}",
                        rows.iter().map(|r| &r.name).collect::<Vec<_>>()
                    )
                });
            assert_eq!(row.status, status, "{version}: {}", row.message);
            assert!(row.message.contains(version), "{}", row.message);
        }
    }

    #[tokio::test]
    async fn opencode_doctor_reports_both_loaded_roots_without_creating_missing_files() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let global = home.join(".config/opencode");
        let selected = temp.path().join("selected");
        super::super::setup::install_provider(
            &home,
            clank_core::Tool::OpenCode,
            &global,
            false,
            false,
            false,
            &mut vec![],
        )
        .unwrap();
        let launch = clank_core::agent_config::LaunchConfig {
            env: std::collections::BTreeMap::from([
                ("HOME".into(), home.to_string_lossy().into()),
                (
                    "XDG_CONFIG_HOME".into(),
                    home.join(".config").to_string_lossy().into(),
                ),
                (
                    "OPENCODE_CONFIG_DIR".into(),
                    selected.to_string_lossy().into(),
                ),
            ]),
            ..Default::default()
        };
        let ambient = crate::agent_env::Stated::default().at(&home, temp.path());
        let rows = provider_user_checks(
            "selected",
            clank_core::Tool::OpenCode,
            Some(&launch),
            temp.path(),
            &ambient,
        )
        .await;
        assert!(
            rows.iter()
                .any(|r| r.status == CheckStatus::Ok
                    && r.name.contains(&global.display().to_string()))
        );
        assert!(
            rows.iter().any(|r| r.status == CheckStatus::Warn
                && r.name.contains(&selected.display().to_string()))
        );
        assert!(!selected.exists());
    }

    fn init_git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let s = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["init", "--quiet", "--initial-branch=main"])
            .status()
            .unwrap();
        assert!(s.success());
        dir
    }

    #[test]
    fn checks_to_json_matches_prior_shape() {
        // typed-json-not-json-macro: checks_to_json must serialize to
        // the same keys+values the old `json!` produced — the
        // `clank doctor --json` array the integration test parses.
        // `json!` here expresses the expected value; key order is
        // irrelevant (`to_value` equality is order-independent).
        let results = vec![
            CheckResult::ok("repo", "a".to_string(), "all good".to_string()),
            CheckResult::warn("user", "b".to_string(), "heads up".to_string()),
            CheckResult::fail("session", "c".to_string(), "broken".to_string()),
        ];
        assert_eq!(
            checks_to_json(&results),
            serde_json::json!([
                {"section": "repo", "name": "a", "status": "ok", "message": "all good"},
                {"section": "user", "name": "b", "status": "warn", "message": "heads up"},
                {"section": "session", "name": "c", "status": "fail", "message": "broken"},
            ])
        );
    }

    #[test]
    fn placement_capability_is_reported_without_probing() {
        // The row is driven by an INJECTED value, so the check is
        // deterministic and `repo_checks` spawns nothing — and it is
        // reported outside a zellij session too, which is when
        // learning your client cannot place panes is most useful.
        use crate::cli::open_zellij::PlacementCapability as P;
        let dir = tempfile::tempdir().unwrap();
        let row = |cap: Option<P>| {
            repo_checks(dir.path(), None, cap)
                .into_iter()
                .find(|r| r.name == "zellij pane placement")
        };
        assert!(row(None).is_none(), "unknown capability says nothing");
        // No zellij USED to be silent, back when the console was the
        // fallback. Now it is the one thing a reader of `doctor` most
        // needs told before running `clank open`.
        let missing = repo_checks(dir.path(), None, Some(P::NoZellij))
            .into_iter()
            .find(|r| r.name == "zellij")
            .expect("no zellij is reported");
        assert_eq!(
            missing.status,
            CheckStatus::Warn,
            "a warning, not a failure"
        );
        assert!(
            missing.message.contains("clank open"),
            "names the one command that needs it: {}",
            missing.message
        );
        assert!(
            missing.message.contains("zellij.dev"),
            "says where to get it: {}",
            missing.message
        );
        assert!(
            row(Some(P::NoZellij)).is_none(),
            "and no PLACEMENT row: there is no client to say anything about"
        );
        assert_eq!(
            row(Some(P::ClientTooOld)).map(|r| r.status),
            Some(CheckStatus::Warn),
            "a client without override-layout must warn: the only other symptom \
             is panes in the wrong place"
        );
        let ok = row(Some(P::ClientSupports)).expect("a supporting client says so");
        assert_eq!(ok.status, CheckStatus::Ok);
        // It names what was PROBED. The line said `stack-panes` for a
        // release after that action stopped being how panes are
        // placed — read by exactly the person debugging placement
        // (nothing-refuses-in-silence).
        assert!(
            ok.message.contains("override-layout") && !ok.message.contains("stack-panes"),
            "names the probed capability: {}",
            ok.message
        );
    }

    #[test]
    fn the_doctor_wants_the_session_start_hook_for_both_tools_in_every_mode() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("settings.json");
        std::fs::write(
            &claude,
            serde_json::json!({"hooks": {"Stop": [{"hooks": [{"command": "clank stop-hook --tool claude"}]}]}})
                .to_string(),
        )
        .unwrap();
        let legacy = check_session_start(&claude, "claude", "d");
        assert_eq!(
            legacy.status,
            CheckStatus::Warn,
            "a legacy-mode claude without the companion is not bound: {}",
            legacy.message
        );
        let path = dir.path().join("hooks.json");
        assert_eq!(
            check_session_start(&path, "codex", "d").status,
            CheckStatus::Warn
        );
        std::fs::write(
            &path,
            serde_json::json!({"hooks": {"Stop": [{"hooks": [{"command": "clank stop-hook --tool codex"}]}]}})
                .to_string(),
        )
        .unwrap();
        let only_stop = check_session_start(&path, "codex", "d");
        assert_eq!(only_stop.status, CheckStatus::Warn);
        assert!(
            only_stop.message.contains("/clear"),
            "{}",
            only_stop.message
        );
        std::fs::write(
            &path,
            serde_json::json!({"hooks": {"SessionStart": [{"hooks": [{"command": "clank stop-hook --tool codex --session-start"}]}]}})
                .to_string(),
        )
        .unwrap();
        assert_eq!(
            check_session_start(&path, "codex", "d").status,
            CheckStatus::Ok
        );
    }

    /// A claude that rewrites its settings drops clank's `id`s
    /// (a-hook-is-known-by-what-it-runs): an id-less SessionStart
    /// entry is installed, and the copies setup piled up while it
    /// could not see them are named.
    #[test]
    fn an_id_less_session_start_is_installed_and_its_copies_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let entry = serde_json::json!({"hooks": [{
            "type": "command",
            "command": "clank stop-hook --tool claude --session-start",
            "timeout": 15
        }]});
        std::fs::write(
            &path,
            serde_json::json!({"hooks": {"SessionStart": [entry]}}).to_string(),
        )
        .unwrap();
        assert_eq!(
            check_session_start(&path, "claude", "d").status,
            CheckStatus::Ok
        );
        std::fs::write(
            &path,
            serde_json::json!({"hooks": {"SessionStart": [entry, entry, entry]}}).to_string(),
        )
        .unwrap();
        let copies = check_session_start(&path, "claude", "d");
        assert_eq!(copies.status, CheckStatus::Warn);
        assert!(
            copies.message.contains("3 clank SessionStart entries"),
            "{}",
            copies.message
        );
    }

    #[test]
    fn the_installed_loop_mode_is_read_as_the_hook_reads_it() {
        use crate::cli::LoopModeArg::Asyncrewake;
        let mode = |command: &str| {
            installed_loop_mode(&serde_json::json!({"hooks": {"Stop": [
                {"hooks": [{"type": "command", "command": command}]}
            ]}}))
            .map(|parsed| parsed.map_err(|e| e.kind()))
        };
        assert_eq!(
            mode("clank stop-hook --tool claude --loop asyncrewake"),
            Some(Ok(Some(Asyncrewake)))
        );
        assert_eq!(
            mode("clank stop-hook --tool claude --loop=asyncrewake"),
            Some(Ok(Some(Asyncrewake)))
        );
        assert_eq!(mode("clank stop-hook --tool claude"), Some(Ok(None)));
        assert!(matches!(
            mode("clank stop-hook --tool claude --loop bogus"),
            Some(Err(_))
        ));
        assert_eq!(mode("/other/hook --loop asyncrewake"), None);
    }

    #[test]
    fn repo_checks_warn_on_missing_gitignore() {
        let dir = init_git_repo();
        let results = repo_checks(dir.path(), None, None);
        let gi = results
            .iter()
            .find(|r| r.name == ".clank/.gitignore")
            .expect("gitignore check ran");
        assert_eq!(gi.status, CheckStatus::Warn);
        assert!(gi.message.contains("clank init"));
    }

    fn check<'a>(results: &'a [CheckResult], name: &str) -> &'a CheckResult {
        results
            .iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("{name} check ran"))
    }

    fn git(dir: &Path, args: &[&str]) {
        let s = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .unwrap();
        assert!(s.success(), "git {args:?}");
    }

    #[test]
    fn repo_checks_flag_a_missing_ignore_and_a_missing_hook_independently() {
        let no_ignore = init_git_repo();
        crate::cli::init::setup_repo_support(no_ignore.path()).unwrap();
        std::fs::remove_file(no_ignore.path().join(".clank/.gitignore")).unwrap();
        let results = repo_checks(no_ignore.path(), None, None);
        let gi = check(&results, ".clank/.gitignore");
        assert_eq!(gi.status, CheckStatus::Warn);
        assert!(gi.message.contains("clank init"), "{}", gi.message);
        assert_eq!(check(&results, "post-rewrite hook").status, CheckStatus::Ok);

        let no_hook = init_git_repo();
        crate::cli::init::setup_repo_support(no_hook.path()).unwrap();
        std::fs::remove_file(
            crate::git_io::post_rewrite_slot(no_hook.path())
                .unwrap()
                .path(),
        )
        .unwrap();
        let results = repo_checks(no_hook.path(), None, None);
        assert_eq!(check(&results, ".clank/.gitignore").status, CheckStatus::Ok);
        let hook = check(&results, "post-rewrite hook");
        assert_eq!(hook.status, CheckStatus::Warn);
        assert!(hook.message.contains("clank init"), "{}", hook.message);
    }

    #[test]
    fn a_linked_worktree_reads_the_hook_from_the_common_dir() {
        let main = init_git_repo();
        git(
            main.path(),
            &["commit", "--quiet", "--allow-empty", "-m", "base"],
        );
        let linked = tempfile::tempdir().unwrap();
        let wt = linked.path().join("wt");
        git(
            main.path(),
            &["worktree", "add", "--quiet", wt.to_str().unwrap()],
        );
        let wt = dunce::canonicalize(&wt).unwrap();
        crate::cli::init::setup_repo_support(&wt).unwrap();
        let common = dunce::canonicalize(main.path())
            .unwrap()
            .join(".git/hooks/post-rewrite");
        assert_eq!(
            std::fs::read_to_string(&common).unwrap(),
            crate::post_rewrite::POST_REWRITE_BODY
        );
        assert_eq!(
            check(&repo_checks(&wt, None, None), "post-rewrite hook").status,
            CheckStatus::Ok
        );

        std::fs::remove_file(&common).unwrap();
        let results = repo_checks(&wt, None, None);
        let hook = check(&results, "post-rewrite hook");
        assert_eq!(hook.status, CheckStatus::Warn);
        let reported = crate::git_io::post_rewrite_slot(&wt).unwrap().path();
        assert_eq!(
            dunce::canonicalize(reported.parent().unwrap()).unwrap(),
            common.parent().unwrap()
        );
        assert!(
            hook.message.contains(&reported.display().to_string()),
            "{}",
            hook.message
        );
        assert_eq!(check(&results, ".clank/.gitignore").status, CheckStatus::Ok);
    }

    #[test]
    fn repo_checks_flag_missing_binary_for_a_skeletonless_agent() {
        // The exact fresh state the check exists for (codex 00fc9b4):
        // rostered via `clank agent add`, never bound, no
        // .clank/agents/<label>/ skeleton — launch feasibility comes
        // from the roster description alone.
        use crate::cli::teams_config::{AgentDescription, RosterRole};
        use clank_core::vocab::Tool;
        let dir = init_git_repo();
        crate::cli::agent::add_repo_roster_agent(
            dir.path(),
            &clank_core::ids::AgentLabel::parse("kimi").unwrap(),
            AgentDescription {
                tool: Tool::OpenCode,
                launch: Some(clank_core::agent_config::LaunchConfig {
                    command: Some("definitely-missing-opencode-binary".into()),
                    ..Default::default()
                }),
                initial_prompt: None,
            },
            RosterRole::Master,
        )
        .unwrap();
        let results = repo_checks(dir.path(), None, None);
        let launch = results
            .iter()
            .find(|r| r.name == "agent: kimi launch")
            .expect("launch check ran despite the missing skeleton");
        assert_eq!(launch.status, CheckStatus::Warn);
        assert!(
            launch
                .message
                .contains("definitely-missing-opencode-binary")
        );
        // And the unbound agent still gets its own warning — the launch
        // check runs IN ADDITION, not instead.
        let agent = results
            .iter()
            .find(|r| r.name == "agent: kimi")
            .expect("agent check ran");
        assert_eq!(agent.status, CheckStatus::Warn);
    }

    /// Binding writes no `config.json`: an agent on the defaults is healthy
    /// once bound, and a directory of an agent off the roster is an orphan
    /// whatever files it holds.
    #[test]
    fn a_bound_agent_on_the_defaults_is_healthy_and_any_unrostered_dir_is_an_orphan() {
        use crate::cli::teams_config::{AgentDescription, RosterRole};
        use clank_core::ids::{AgentLabel, SessionId};
        use clank_core::vocab::Tool;
        let dir = init_git_repo();
        let codex = AgentLabel::parse("codex").unwrap();
        crate::cli::agent::add_repo_roster_agent(
            dir.path(),
            &codex,
            AgentDescription {
                tool: Tool::Codex,
                launch: None,
                initial_prompt: None,
            },
            RosterRole::Master,
        )
        .unwrap();
        for (label, session) in [
            (&codex, "session-one"),
            (&AgentLabel::parse("gone").unwrap(), "session-two"),
        ] {
            let session = SessionId::parse(session).unwrap();
            crate::agent_store::bind_session_to_agent(dir.path(), label, Tool::Codex, &session)
                .unwrap();
            assert!(!agent_config_path(dir.path(), label).exists());
        }
        let results = repo_checks(dir.path(), None, None);
        let agent = results
            .iter()
            .find(|r| r.name == "agent: codex")
            .expect("agent check ran");
        assert_eq!(agent.status, CheckStatus::Ok, "{}", agent.message);
        assert!(agent.message.contains("session-one"), "{}", agent.message);
        let orphan = results
            .iter()
            .find(|r| r.name == "agent: gone")
            .expect("the unrostered directory is reported");
        assert_eq!(orphan.status, CheckStatus::Warn);
        assert!(orphan.message.contains("orphan"), "{}", orphan.message);
    }

    /// Each OpenCode agent's launch says whether it disables the idle
    /// unload, sets its own timeout, or cannot be read for it; and which
    /// server takes the setting. Other tools get no such check.
    #[test]
    fn an_opencode_agents_launch_reports_its_idle_unload() {
        use crate::cli::teams_config::{AgentDescription, RosterRole};
        use clank_core::agent_config::LaunchConfig;
        use clank_core::vocab::Tool;
        let dir = init_git_repo();
        let add = |name: &str, tool: Tool, role: RosterRole, launch: Option<(&str, &[&str])>| {
            crate::cli::agent::add_repo_roster_agent(
                dir.path(),
                &clank_core::ids::AgentLabel::parse(name).unwrap(),
                AgentDescription {
                    tool,
                    launch: launch.map(|(content, args)| LaunchConfig {
                        command: None,
                        args: args.iter().map(|a| a.to_string()).collect(),
                        env: [(
                            crate::cli::opencode_launch::CONFIG_CONTENT.to_string(),
                            content.to_string(),
                        )]
                        .into(),
                        ..Default::default()
                    }),
                    initial_prompt: None,
                },
                role,
            )
            .unwrap();
        };
        add("codex", Tool::Codex, RosterRole::Master, None);
        add(
            "kept",
            Tool::OpenCode,
            RosterRole::Standby,
            Some((r#"{"model":"m/k"}"#, &["--standalone"])),
        );
        add(
            "short",
            Tool::OpenCode,
            RosterRole::Standby,
            Some((
                r#"{"experimental":{"location_idle_timeout":"30 minutes"}}"#,
                &["--server", "http://h:1"],
            )),
        );
        add(
            "odd",
            Tool::OpenCode,
            RosterRole::Standby,
            Some(("[1]", &[])),
        );
        let results = opencode_idle_unload_checks(dir.path(), None);
        let check = |name: &str| {
            results
                .iter()
                .find(|r| r.name == format!("agent: {name} opencode idle unload"))
                .unwrap_or_else(|| panic!("{name}: {results:?}"))
        };
        assert_eq!(results.len(), 3, "{results:?}");
        let kept = check("kept");
        assert_eq!(kept.status, CheckStatus::Ok, "{}", kept.message);
        assert!(kept.message.contains("to false"), "{}", kept.message);
        assert!(kept.message.contains("private server"), "{}", kept.message);
        let short = check("short");
        assert_eq!(short.status, CheckStatus::Warn, "{}", short.message);
        assert!(short.message.contains("to 30 minutes"), "{}", short.message);
        assert!(
            short.message.contains("server at http://h:1"),
            "{}",
            short.message
        );
        let odd = check("odd");
        assert_eq!(odd.status, CheckStatus::Warn, "{}", odd.message);
        assert!(odd.message.contains("cannot tell"), "{}", odd.message);
        assert!(odd.message.contains("already running"), "{}", odd.message);
    }

    /// An interrupting source without a usable description is a warning,
    /// naming the source and the field, never a failure: the source still
    /// runs.
    #[test]
    fn repo_checks_warn_about_an_undescribed_interrupting_source() {
        use crate::cli::teams_config::{AgentDescription, RosterRole};
        use clank_core::vocab::Tool;
        let dir = init_git_repo();
        let label = clank_core::ids::AgentLabel::parse("assistent").unwrap();
        crate::cli::agent::add_repo_roster_agent(
            dir.path(),
            &label,
            AgentDescription {
                tool: Tool::Codex,
                launch: None,
                initial_prompt: None,
            },
            RosterRole::Master,
        )
        .unwrap();
        let source = clank_core::agent_config::CommandSource {
            interrupt: true,
            interrupt_message: None,
            name: "voice".into(),
            command: vec!["true".into()],
            reply_command: None,
            receipt_command: None,
            glyph: None,
            stop_grace: None,
        };
        let cfg = clank_core::agent_config::AgentConfig {
            wait_events: vec![clank_core::agent_config::WaitEventSource::Command(source)],
            ..Default::default()
        };
        crate::agent_store::update_agent_config(dir.path(), &label, |stored| *stored = cfg)
            .unwrap();
        let results = repo_checks(dir.path(), None, None);
        let check = results
            .iter()
            .find(|r| r.name == "agent: assistent interruptions")
            .expect("interruption check ran");
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(
            check.message.contains("`voice`") && check.message.contains("interrupt_message"),
            "{}",
            check.message
        );
    }

    /// An agent config from when watches chose a delivery: its
    /// `delivery` is ignored on load and named here so it can go.
    #[test]
    fn repo_checks_name_an_ignored_delivery_field() {
        use crate::cli::teams_config::{AgentDescription, RosterRole};
        use clank_core::vocab::Tool;
        let dir = init_git_repo();
        let label = clank_core::ids::AgentLabel::parse("watcher").unwrap();
        crate::cli::agent::add_repo_roster_agent(
            dir.path(),
            &label,
            AgentDescription {
                tool: Tool::Codex,
                launch: None,
                initial_prompt: None,
            },
            RosterRole::Master,
        )
        .unwrap();
        let path = agent_config_path(dir.path(), &label);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            br#"{"wait_events":[{"kind":"github","repo":"o/r","events":["pr_opened"],"delivery":"poll"}]}"#,
        )
        .unwrap();
        let cfg = load_agent_config(dir.path(), &label)
            .expect("the old config loads")
            .expect("present");
        assert_eq!(cfg.wait_events.len(), 1);
        let results = repo_checks(dir.path(), None, None);
        let check = results
            .iter()
            .find(|r| r.name == "agent: watcher github watches")
            .expect("the ignored field is reported");
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(
            check.message.contains("`delivery`") && check.message.contains("o/r"),
            "{}",
            check.message
        );

        std::fs::write(
            &path,
            br#"{"wait_events":[{"kind":"github","repo":"o/r","events":["pr_opened"]}]}"#,
        )
        .unwrap();
        assert!(
            !repo_checks(dir.path(), None, None)
                .iter()
                .any(|r| r.name == "agent: watcher github watches"),
            "a clean config says nothing",
        );
    }

    #[test]
    fn check_skill_file_ok_on_match() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("SKILL.md");
        std::fs::write(&p, "expected").unwrap();
        let r = check_skill_file(&p, "expected", "test");
        assert_eq!(r.status, CheckStatus::Ok);
    }

    #[test]
    fn check_skill_file_warn_on_drift() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("SKILL.md");
        std::fs::write(&p, "drifted").unwrap();
        let r = check_skill_file(&p, "expected", "test");
        assert_eq!(r.status, CheckStatus::Warn);
        assert!(r.message.contains("--force"));
    }

    #[test]
    fn check_setup_asset_reports_old_setup_without_force_but_drift_with_it() {
        // The report-text regression: a manifest-backed OLD version
        // must read as setup-upgradable with NO flag, or the user
        // learns to reach for --force where the drift guard needs it
        // (setup-overwrites-its-own-old-versions).
        let dir = tempfile::tempdir().unwrap();
        let rel = "SKILL.md";
        std::fs::write(dir.path().join(rel), "old setup content").unwrap();
        let asset = crate::cli::setup::OwnedAsset {
            rel: rel.to_string(),
            expected: "new content".to_string(),
            canonical_alternates: Vec::new(),
        };
        let mut manifest = crate::cli::setup::SetupManifest::new();
        manifest.insert(
            rel.to_string(),
            crate::cli::setup::content_hash("old setup content"),
        );
        let r = check_setup_asset(dir.path(), &asset, &manifest);
        assert_eq!(r.status, CheckStatus::Warn);
        assert!(r.message.contains("old setup version"), "{}", r.message);
        assert!(
            r.message.contains("no --force needed"),
            "an old setup version must be told plain setup upgrades it: {}",
            r.message
        );
        assert!(
            !r.message.contains("setup --force"),
            "an old setup version must not be told to force: {}",
            r.message
        );

        // The same bytes with NO provenance are drift, and the flag stays.
        let r = check_setup_asset(dir.path(), &asset, &crate::cli::setup::SetupManifest::new());
        assert!(r.message.contains("setup --force"), "{}", r.message);
    }

    #[test]
    fn check_skill_file_warn_on_missing() {
        let dir = tempfile::tempdir().unwrap();
        let r = check_skill_file(&dir.path().join("nope.md"), "x", "test");
        assert_eq!(r.status, CheckStatus::Warn);
        assert!(r.message.contains("clank setup"));
    }

    #[test]
    fn check_hook_entry_ok_for_the_command_alone() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        std::fs::write(
            &p,
            r#"{"hooks":{"Stop":[
                {"hooks":[{"type":"command","command":"clank stop-hook --tool claude"}]}
            ]}}"#,
        )
        .unwrap();
        let r = check_hook_entry(&p, "claude", "test");
        assert_eq!(r.status, CheckStatus::Ok);
    }

    #[test]
    fn check_hook_entry_warn_when_missing_clank_hook() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        std::fs::write(
            &p,
            r#"{"hooks":{"Stop":[
                {"hooks":[{"type":"command","command":"/other/hook"}]}
            ]}}"#,
        )
        .unwrap();
        let r = check_hook_entry(&p, "claude", "test");
        assert_eq!(r.status, CheckStatus::Warn);
    }

    #[test]
    fn check_hook_entry_warn_when_no_stop_array() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        std::fs::write(&p, r#"{"hooks":{}}"#).unwrap();
        let r = check_hook_entry(&p, "claude", "test");
        assert_eq!(r.status, CheckStatus::Warn);
    }

    #[test]
    fn session_checks_clank_agent_override_resolves_without_session_binding() {
        // Regression: codex 3808a0d called out that doctor was
        // failing identity when CLANK_AGENT was set but no agent
        // config had a matching session binding. The pure
        // resolver succeeds in that case (override > session
        // lookup), and doctor must mirror that — otherwise it
        // disagrees with `clank wait` / `clank auto` which both
        // happily run with just the override.
        let dir = init_git_repo();
        let repo = dir.path().to_path_buf();

        let results = session_checks(
            Some(&repo),
            &crate::agent_env::Stated::saying(&[("CLANK_AGENT", "alice")]),
        );
        let identity = results
            .iter()
            .find(|r| r.name == "identity")
            .expect("identity check ran");
        assert_eq!(
            identity.status,
            CheckStatus::Ok,
            "expected OK for CLANK_AGENT override; got {:?}: {}",
            identity.status,
            identity.message
        );
        assert!(
            identity.message.contains("alice") && identity.message.contains("CLANK_AGENT"),
            "identity message should attribute to override: {}",
            identity.message
        );
    }

    /// Broken session variables are an identity failure even with
    /// CLANK_AGENT set: falling back to the name would hand a
    /// conflicting or malformed session whatever label it inherited.
    #[test]
    fn broken_session_env_is_not_rescued_by_clank_agent() {
        let dir = init_git_repo();
        let repo = dir.path().to_path_buf();
        let cases: [&[(&str, &str)]; 2] = [
            &[
                ("CLANK_AGENT", "alice"),
                (
                    "CLAUDE_CODE_SESSION_ID",
                    "742f6a04-f174-409a-ab01-419a16c5f372",
                ),
                ("CODEX_THREAD_ID", "019e5385-ed97-7603-8561-dd9024328ff9"),
            ],
            &[
                ("CLANK_AGENT", "alice"),
                ("CLAUDE_CODE_SESSION_ID", "not/a/valid/session"),
            ],
        ];
        for set in cases {
            let results = session_checks(Some(&repo), &crate::agent_env::Stated::saying(set));
            let check = |name: &str| results.iter().find(|r| r.name == name).unwrap();
            assert_eq!(check("env").status, CheckStatus::Warn, "{set:?}");
            let identity = check("identity");
            assert_eq!(
                identity.status,
                CheckStatus::Fail,
                "{set:?}: {}",
                identity.message
            );
            assert!(!identity.message.contains("alice"), "{}", identity.message);
        }
    }
}
