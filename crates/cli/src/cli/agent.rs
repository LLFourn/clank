//! `clank agent` — the repo's ROSTER plus the user-scope agent
//! library (`repo-agents-no-team`).
//!
//! The repo config's `agents` IS the operating roster: a flat
//! `BTreeMap<AgentLabel, RosterAgent>` where each entry carries
//! its definition (tool / launch / initial_prompt) AND its role
//! (master / commit / gate). There is no separate `team`.
//! `agent add` is ONE step (definition + role); `agent make-master`
//! picks the master; the ROLE RESOLVER
//! (`agent_store::try_resolve_via_team`) reads the roster directly.
//! Per machine, `.clank/agents/<label>/config.json` holds the agent's
//! settings and `state.json` its session. `list` joins the resolved set
//! with each agent's binding.

use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::Serialize;

use crate::agent_store::load_agent_config;
use crate::cli::session_holder::{self, ClaudeQuery, Holder};
use crate::cli::team::read_user_config;
use crate::cli::teams_config::{
    AgentDescription, RepoConfigFile, ReviewKind, RosterAgent, RosterRole,
};
use clank_core::agent_config::{AgentConfig, LaunchConfig, Session};
use clank_core::ids::AgentLabel;
use clank_core::vocab::{AutoMode, Tool};
use std::collections::{BTreeMap, BTreeSet};

use super::{
    AgentAddArgs, AgentArgs, AgentCloneArgs, AgentCmd, AgentConfigArgs, AgentListArgs,
    AgentPromoteArgs, AgentRemoveArgs, AgentSetReviewArgs, AgentStartArgs, AgentSwapArgs,
    resolve_repo,
};
use crate::shell_quote::shell_quote;

#[cfg(test)]
#[path = "agent_clone_tests.rs"]
mod clone_tests;

#[cfg(test)]
#[path = "agent_pin_tests.rs"]
mod pin_tests;

pub async fn run(args: AgentArgs) -> anyhow::Result<()> {
    match args.command {
        AgentCmd::List(a) => list(a),
        AgentCmd::Start(a) => start(a).await,
        AgentCmd::Add(a) => add(a),
        AgentCmd::Clone(a) => clone(a),
        AgentCmd::Bind(a) => super::agent_bind::run(a),
        AgentCmd::Promote(a) => promote(a),
        AgentCmd::Remove(a) => remove(a),
        AgentCmd::SetReview(a) => set_review(a),
        AgentCmd::Swap(a) => swap(a),
        AgentCmd::Config(a) => launch(a).await,
    }
}

#[derive(Debug, Serialize)]
struct AgentRow {
    label: String,
    role: String,
    /// `—` for master; `commit` / `gate` for reviewers.
    review: String,
    bound: bool,
    tool: Option<String>,
    session_id: Option<String>,
    /// The roster's tool, when the bound session is another tool's: the
    /// next start runs this one fresh.
    #[serde(skip_serializing_if = "Option::is_none")]
    configured_tool: Option<String>,
    model: super::agent_model::ModelView,
}

impl AgentRow {
    fn from_join(
        label: &AgentLabel,
        role: &str,
        review: &str,
        declared_tool: Tool,
        session: Option<&Session>,
    ) -> Self {
        let (bound, tool_str, session_id) = match session {
            // Session.tool wins for the displayed tool when bound —
            // it's the tool actually running the agent.
            Some(s) => (
                true,
                Some(s.tool.as_str().to_string()),
                Some(s.id.as_str().to_string()),
            ),
            None => (false, Some(declared_tool.as_str().to_string()), None),
        };
        Self {
            label: label.as_str().to_string(),
            role: role.to_string(),
            review: review.to_string(),
            bound,
            tool: tool_str,
            session_id,
            configured_tool: superseded_session(declared_tool, session)
                .map(|_| declared_tool.as_str().to_string()),
            model: Default::default(),
        }
    }

    fn with_model(mut self, model: super::agent_model::ModelView) -> Self {
        self.model = model;
        self
    }
}

impl AgentRow {
    /// The tool column: the running tool, and the configured one beside it
    /// when the next start will switch.
    fn tool_shown(&self) -> String {
        let tool = self.tool.as_deref().unwrap_or("—");
        match &self.configured_tool {
            Some(next) => format!("{tool} → {next} next start"),
            None => tool.to_string(),
        }
    }
}

fn list(args: AgentListArgs) -> anyhow::Result<()> {
    let repo = resolve_repo(args.repo.as_deref())?;
    let rows = list_rows(&repo, &crate::agent_env::Process)?;
    if args.json {
        let s = serde_json::to_string_pretty(&rows)?;
        println!("{s}");
    } else {
        print_human(&rows);
    }
    Ok(())
}

/// The roster's rows, master first, each session's record found as
/// `caller` launching it would find it.
fn list_rows(repo: &Path, caller: &dyn crate::agent_env::Ambient) -> anyhow::Result<Vec<AgentRow>> {
    let repo = repo.to_path_buf();
    // Registration is the resolved roster set; skeleton supplies
    // session state only.
    let Some(set) = crate::agent_store::try_resolve_via_team(&repo)? else {
        anyhow::bail!(
            "this repo has no master agent. Run `clank init --team <name>` or \
             `clank agent make-master <agent>` to set one."
        );
    };
    let mut rows: Vec<AgentRow> = Vec::new();
    let model = |desc: &AgentDescription, bound: Option<&Session>| {
        super::agent_model::ModelView::of(&repo, desc, bound, caller)
    };
    // Master first.
    {
        let bound = crate::agent_store::binding(&repo, &set.master)?;
        rows.push(
            AgentRow::from_join(
                &set.master,
                "master",
                "—",
                set.master_desc.tool,
                bound.as_ref(),
            )
            .with_model(model(&set.master_desc, bound.as_ref())),
        );
    }
    for r in &set.members {
        let bound = crate::agent_store::binding(&repo, &r.label)?;
        rows.push(
            AgentRow::from_join(
                &r.label,
                r.role.resolved().as_str(),
                role_word(r.role),
                r.desc.tool,
                bound.as_ref(),
            )
            .with_model(model(&r.desc, bound.as_ref())),
        );
    }
    Ok(rows)
}

fn print_human(rows: &[AgentRow]) {
    if rows.is_empty() {
        println!("no agents registered");
        return;
    }
    // Column widths sized to the data.
    let w_label = rows.iter().map(|r| r.label.len()).max().unwrap_or(5).max(5);
    let w_role = rows.iter().map(|r| r.role.len()).max().unwrap_or(4).max(4);
    let w_bound = 5; // "BOUND"
    let tools: Vec<String> = rows.iter().map(AgentRow::tool_shown).collect();
    let w_tool = tools.iter().map(String::len).max().unwrap_or(4).max(4);
    let models: Vec<String> = rows
        .iter()
        .map(|r| {
            Some(r.model.brief())
                .filter(|b| !b.is_empty())
                .unwrap_or("—".into())
        })
        .collect();
    let w_model = models
        .iter()
        .map(|m| m.chars().count())
        .max()
        .unwrap_or(5)
        .max(5);
    println!(
        "{:<w_label$}  {:<w_role$}  {:<w_bound$}  {:<w_tool$}  {:<w_model$}  SESSION",
        "LABEL", "ROLE", "BOUND", "TOOL", "MODEL"
    );
    for ((r, tool), model) in rows.iter().zip(&tools).zip(&models) {
        let bound = if r.bound { "yes" } else { "NO" };
        let session = r.session_id.as_deref().unwrap_or("—");
        // Shorten session ID for the human view; JSON keeps the full id.
        let session_short: String = session.chars().take(8).collect();
        let session_display = if session == "—" {
            "—".to_string()
        } else {
            format!("{session_short}…")
        };
        let pad = w_model.saturating_sub(model.chars().count());
        println!(
            "{:<w_label$}  {:<w_role$}  {:<w_bound$}  {:<w_tool$}  {model}{:pad$}  {session_display}",
            r.label, r.role, bound, tool, ""
        );
    }
}

/// `clank agent start <name>`: exec into the agent's CLI tool.
///
/// Two paths:
/// - **Resume** (declaration + bound session): exec with the
///   configured launch profile + session-restore suffix.
/// - **Bootstrap** (declaration but no bound session): exec the bare
///   tool, which binds its
///   session as it starts; an OpenCode session is bound by clank
///   before the exec ([`compose_unbound_launch`]). Subsequent calls hit
///   the resume path.
///   Plan: `agent-start-bootstraps-missing-skeleton`.
///
/// Launch profile source: the merged declaration's `launch`
/// field (per `agent-add-cli-and-repo-scope`). The session comes from
/// the agent's binding.
async fn start(args: AgentStartArgs) -> anyhow::Result<()> {
    start_with(
        args,
        Purpose::Start,
        session_holder::find,
        &super::opencode_fork::Cli,
        &super::agy_fork::Cli::default(),
        exec_composed,
    )
    .await
    .map(|_| ())
}

/// The bound session the roster has moved away from: its tool is not
/// the configured one, so the next start launches the configured tool
/// fresh with its own profile, and this session is set aside, not
/// resumed. One tool's session never runs with another tool's profile.
pub(crate) fn superseded_session(configured: Tool, bound: Option<&Session>) -> Option<&Session> {
    bound.filter(|s| s.tool != configured)
}

/// The fork intent the next start follows. One for another tool than
/// the configured one, or under a superseded binding, would mix one tool
/// with another's launch: it is set aside, and on a real start (not
/// `print`) retired, so it cannot later gate the fresh session's bind
/// either.
fn fork_intent(
    repo: &Path,
    label: &AgentLabel,
    configured: Tool,
    superseded: Option<&Session>,
    print: bool,
) -> anyhow::Result<Option<crate::cli::fork::ForkSpec>> {
    let Some(spec) = crate::cli::fork::load_fork_spec(repo, label)? else {
        return Ok(None);
    };
    if superseded.is_none() && spec.tool == configured {
        return Ok(Some(spec));
    }
    eprintln!(
        "a {} fork intent for `{label}` is set aside: it is configured for {}{}",
        spec.tool.as_str(),
        configured.as_str(),
        if print {
            "; a real start retires it"
        } else {
            ", so it is retired"
        }
    );
    if !print {
        crate::cli::fork::take_fork_spec(repo, label)?;
    }
    Ok(None)
}

/// Whether `start_with` launches the agent or only shows what a launch
/// would run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Start,
    /// What the agent's next start runs. A pane already running it is
    /// said, not refused: nothing is launched.
    Preview,
}

/// Who already runs the agent, its bound session if it has one:
/// [`session_holder::find`], or a test's answer.
type FindHolder = fn(Option<&Session>, &AgentLabel, &Path, ClaudeQuery) -> Holder;

/// What runs a composed launch: [`exec_composed`], or a test's recorder.
type Exec = fn(ComposedLaunch, Option<&Path>) -> anyhow::Result<()>;

/// Refuse to start an agent with no bound session when a live pane in the
/// repo's workspace already runs it, or may.
fn refuse_a_second_fresh_copy(
    find_holder: FindHolder,
    label: &AgentLabel,
    repo: &Path,
    claude: ClaudeQuery,
) -> anyhow::Result<()> {
    match find_holder(None, label, repo, claude) {
        Holder::Pane { session, tab } => anyhow::bail!(
            "`{label}` already has a live pane in this repo's tab (zellij session `{session}`, \
             tab `{tab}`). Starting it here would run a second copy. Use that pane, or close \
             it first."
        ),
        Holder::Uncertain { session, why } => anyhow::bail!(
            "whether `{label}` already has a live pane in this repo's tab (zellij session \
             `{session}`) cannot be known: {why}. Starting it here could run a second copy. \
             Rename that pane to one agent's label, then retry."
        ),
        Holder::Nobody | Holder::ClaudeBackground { .. } => Ok(()),
    }
}

/// `agent start`, or its preview. With `print`, the composed launch is
/// printed and returned instead of run.
async fn start_with(
    args: AgentStartArgs,
    purpose: Purpose,
    find_holder: FindHolder,
    opencode: &dyn super::opencode_fork::Api,
    agy: &dyn super::agy_fork::Acp,
    exec: Exec,
) -> anyhow::Result<Option<ComposedLaunch>> {
    let print = args.print || purpose == Purpose::Preview;
    let repo = resolve_repo(args.repo.as_deref())?;
    let label = AgentLabel::parse(&args.name)
        .map_err(|e| anyhow::anyhow!("invalid agent label `{}`: {e}", args.name))?;

    // Registration is the resolved roster set. The agent's
    // description (tool / launch / initial_prompt) comes from
    // there; the agent's own files supply only session + auto_mode.
    let Some(set) = crate::agent_store::try_resolve_via_team(&repo)? else {
        anyhow::bail!(
            "this repo has no master agent. Run `clank init --team <name>` or \
             `clank agent make-master <agent>` to set one."
        );
    };
    let desc = find_in_set(&set, &label).ok_or_else(|| {
        anyhow::anyhow!(
            "no agent `{}` on this repo's roster (master/reviewers: {})",
            args.name,
            registered_labels(&set).join(", ")
        )
    })?;
    // Every launch below runs `desc.tool`: a bound session or fork intent
    // of another tool is set aside.
    launchable(desc.tool, desc.launch.as_ref())
        .with_context(|| format!("`{label}` cannot be started as configured"))?;
    if !print {
        ensure_repository(&repo)?;
    }

    let cfg = load_agent_config(&repo, &label)?;
    let (bound, resume_pending) = crate::agent_store::resume_pending(&repo, &label)?;
    let bound = bound.as_ref();
    let superseded = superseded_session(desc.tool, bound);
    let bound_session = bound.filter(|_| superseded.is_none());
    if let Some(old) = superseded {
        eprintln!(
            "`{label}` is configured for {new} but bound to a {old_tool} session ({id}); \
             {verb} {new} fresh. The {old_tool} session stays bound until the new one \
             is bound (for opencode, before it launches), and can still be resumed by \
             hand with {old_tool}.",
            new = desc.tool.as_str(),
            old_tool = old.tool.as_str(),
            id = old.id.as_str(),
            verb = if print {
                "the next start runs"
            } else {
                "starting"
            },
        );
    }
    if bound_session.map_or(desc.tool, |s| s.tool) == Tool::Grok {
        super::grok_launch::validate_profile(desc.launch.as_ref())?;
    }

    // Each arm captures the tool ITS composer runs — the fork spec's or
    // the bound session's tool wins over the roster description, which
    // can be stale (a codex session under a since-changed claude roster
    // entry must still get codex launch side effects; codex ff3ca44).
    let mut grok_checked = false;
    let mut consume_fork = false;
    let mut await_check_in = None;
    let mut attaches = false;
    let (mut composed, launch_tool) = match bound_session {
        // A seeded fork spec (clank fork) takes precedence over the
        // plain bootstrap on first launch: fork the source session
        // with the orientation prompt; the forked id then binds via
        // the env-var hook and later starts hit the resume path. The
        // Non-Grok spec is ONE-SHOT — consume (delete) on a real launch so
        // a later relaunch with a lost binding can't re-fork the
        // ancestor (fork-session-id-chaining). Grok retains its stable
        // preparation intent until the intended child binds. `--print` peeks.
        None => {
            // Before the fork intent, which a real start consumes: a
            // refusal must leave everything as it was. A preview starts
            // nothing, so it has no second copy to refuse.
            if !print {
                refuse_a_second_fresh_copy(
                    find_holder,
                    &label,
                    &repo,
                    ClaudeQuery::for_launch(&repo, desc.launch.as_ref()),
                )?;
            }
            let spec = fork_intent(&repo, &label, desc.tool, superseded, print)?;
            match spec {
                Some(spec) if spec.tool == Tool::Grok => {
                    if print {
                        eprintln!(
                            "Grok fork: prepare history in {} through ACP, then launch the child; preview does not prepare or consume the intent",
                            repo.display()
                        );
                        let preview = compose_preparation_preview(&repo, &label);
                        print_composed(&preview);
                        return Ok(Some(preview));
                    }
                    let provider =
                        super::grok_launch::Provider::resolve(desc.launch.as_ref(), &repo)?;
                    super::setup::ensure_launch_setup(&repo, spec.tool, desc.launch.as_ref())
                        .await?;
                    super::grok_setup::launch_ready(&repo, &label, &provider).await?;
                    grok_checked = true;
                    let prepared = super::grok_launch::prepare(&repo, &label, &provider).await
                        .with_context(|| format!("Grok fork preparation failed; worktree `{}` and launch intent remain available", repo.display()))?;
                    (
                        compose_prepared_grok(&repo, &label, &desc, &prepared),
                        Tool::Grok,
                    )
                }
                Some(spec) if spec.prepares_child() => {
                    if print {
                        eprintln!("{}", preparation_note(&spec, &repo));
                        let preview = compose_preparation_preview(&repo, &label);
                        print_composed(&preview);
                        if spec.tool == Tool::OpenCode {
                            print_idle_unload(
                                &opencode_backend(&repo, desc.launch.as_ref()).env,
                                desc.launch.as_ref(),
                            );
                        }
                        return Ok(Some(preview));
                    }
                    super::setup::ensure_launch_setup(&repo, spec.tool, desc.launch.as_ref())
                        .await?;
                    consume_fork = true;
                    let composed = if spec.tool == Tool::OpenCode {
                        compose_prepared_opencode(
                            &repo, &label, &desc, superseded, &spec, opencode,
                        )?
                    } else {
                        compose_prepared_agy(&repo, &label, &desc, superseded, &spec, agy).await?
                    };
                    (composed, spec.tool)
                }
                spec => {
                    let tool = spec.as_ref().map_or(desc.tool, |s| s.tool);
                    if !print {
                        super::setup::ensure_launch_setup(&repo, tool, desc.launch.as_ref())
                            .await?;
                        consume_fork = spec.is_some();
                    }
                    (
                        compose_unbound_launch(
                            &repo,
                            &label,
                            &desc,
                            cfg.as_ref(),
                            superseded,
                            spec.as_ref(),
                            print,
                            opencode,
                        )?,
                        tool,
                    )
                }
            }
        }
        Some(session) => {
            let holder = match (
                find_holder(
                    Some(session),
                    &label,
                    &repo,
                    ClaudeQuery::for_launch(&repo, desc.launch.as_ref()),
                ),
                purpose,
            ) {
                (
                    Holder::Pane {
                        session: held_in,
                        tab,
                    },
                    Purpose::Preview,
                ) => {
                    eprintln!(
                        "`{label}` is running now in zellij session `{held_in}`, tab `{tab}`; \
                     this is what its next start runs"
                    );
                    Holder::Nobody
                }
                (
                    Holder::Uncertain {
                        session: held_in,
                        why,
                    },
                    Purpose::Preview,
                ) => {
                    eprintln!(
                        "`{label}` may be running now in zellij session `{held_in}` ({why}); this \
                     is what its next start runs"
                    );
                    Holder::Nobody
                }
                (holder, _) => holder,
            };
            let now = time::OffsetDateTime::now_utc();
            let unconfirmed = !print
                && session.tool == Tool::Claude
                && never_checked_in(resume_pending.as_ref(), now, &holder);
            match holder {
                Holder::Pane {
                    session: held_in,
                    tab,
                } => anyhow::bail!(
                    "`{label}` is already running in zellij session `{held_in}`, tab `{tab}`. \
                 This pane would resume the same {} conversation a second time, which {} \
                 refuses. Close that pane, or attach to that session instead \
                 (`zellij attach {held_in}`).",
                    session.tool.as_str(),
                    session.tool.as_str(),
                ),
                Holder::Uncertain {
                    session: held_in,
                    why,
                } => anyhow::bail!(
                    "`{label}` may already be running in zellij session `{held_in}`: {why}. This \
                 pane could resume the same {} conversation a second time. Rename that pane \
                 to one agent's label, then retry.",
                    session.tool.as_str(),
                ),
                Holder::ClaudeBackground { short_id } => {
                    attaches = true;
                    (
                        compose_attach_launch(
                            session.tool,
                            &label,
                            desc.launch.as_ref(),
                            &short_id,
                        ),
                        session.tool,
                    )
                }
                Holder::Nobody if unconfirmed => {
                    super::setup::ensure_launch_setup(&repo, session.tool, desc.launch.as_ref())
                        .await?;
                    (
                        start_fresh_after_unconfirmed(&repo, &label, &desc, session, now)?,
                        Tool::Claude,
                    )
                }
                Holder::Nobody => {
                    if !print {
                        super::setup::ensure_launch_setup(
                            &repo,
                            session.tool,
                            desc.launch.as_ref(),
                        )
                        .await?;
                    }
                    if session.tool == Tool::Claude {
                        await_check_in = Some(session.id.clone());
                    }
                    if session.tool == Tool::Grok {
                        let provider =
                            super::grok_launch::Provider::resolve(desc.launch.as_ref(), &repo)?;
                        super::grok_launch::validate_resume(&provider, &repo, session.id.as_str())?;
                    }
                    let orientation = unlaunched_child(&repo, &label, session)?;
                    consume_fork = orientation.is_some();
                    let resumed = if session.tool == Tool::OpenCode && orientation.is_none() {
                        opencode_session_to_resume(
                            &repo,
                            &label,
                            desc.launch.as_ref(),
                            session,
                            print,
                            opencode,
                        )?
                    } else {
                        session.clone()
                    };
                    let prompt = match orientation {
                        Some(spec) => Some(spec.prompt),
                        None => start_prompt(&desc, cfg.as_ref(), session.tool)?,
                    };
                    (
                        compose_launch(
                            &repo,
                            &label,
                            &resumed,
                            desc.launch.as_ref(),
                            prompt.as_deref(),
                        ),
                        session.tool,
                    )
                }
            }
        }
    };

    // The selected repo is the launch's working directory, whatever this
    // process's is: its store is resolved there from the composed
    // environment (the bound/fork tool can override the roster) and pinned,
    // so the child, setup, trust, the start's check-in and every probe of
    // the store name the same one. Pinning reads only, so a preview shows
    // the environment the start hands its child.
    let store = match launch_tool {
        Tool::Claude | Tool::Codex => {
            let launch = LaunchConfig {
                command: Some(composed.program.clone()),
                args: composed.args.clone(),
                env: composed.env_overrides.clone(),
                ..LaunchConfig::default()
            };
            let store = super::setup::LaunchStore::of(
                &repo,
                launch_tool,
                Some(&launch),
                &crate::agent_env::Process,
            )?;
            store.pin(&mut composed.env_overrides, &mut composed.env_unset);
            Some(store)
        }
        _ => None,
    };

    if print {
        print_composed(&composed);
        if launch_tool == Tool::OpenCode {
            print_idle_unload(&composed.env_overrides, desc.launch.as_ref());
        }
        return Ok(Some(composed));
    }

    if launch_tool == Tool::Grok && !grok_checked {
        let provider = super::grok_launch::Provider::resolve(desc.launch.as_ref(), &repo)?;
        super::grok_setup::launch_ready(&repo, &label, &provider).await?;
    }

    // Each tool shows an interactive "do you trust this directory?" prompt
    // for a repo root its selected profile has no decision for, and every
    // launch flows through THIS exec (every zellij pane runs `clank agent
    // start`), so trust prepared here is prepared everywhere
    // (codex-trust-at-launch). A trust that cannot be written refuses the
    // start: the agent would come up waiting on a prompt nobody answers.
    if let Some(store) = &store {
        if launch_tool == Tool::Claude {
            super::claude_trust::prepare(store.config_home(), &repo).await?;
        } else {
            pre_launch_codex_trust(&repo, store.store())?;
        }
    }

    let attempt = match &store {
        Some(store) if checks_in_at_start(launch_tool) && !attaches => {
            let attempt = launched_attempt(
                &repo,
                launch_tool,
                store,
                await_check_in.clone(),
                time::OffsetDateTime::now_utc(),
            )?;
            composed.env_overrides.insert(
                crate::agent_env::ENV_CLANK_START_ATTEMPT.into(),
                attempt.id.clone(),
            );
            Some(attempt)
        }
        _ => None,
    };

    // Failed setup or trust preparation must leave the one-shot fork retryable.
    // agy's trust names the repo, so it must run there to be the workspace
    // that trust covers.
    let workdir =
        matches!(launch_tool, Tool::Grok | Tool::Claude | Tool::Agy).then_some(repo.as_path());
    launch_consuming_fork(&repo, &label, consume_fork, || {
        if let Some(session) = &await_check_in
            && let Err(e) = crate::agent_store::arm_resume(
                &repo,
                &label,
                session,
                time::OffsetDateTime::now_utc(),
            )
        {
            eprintln!("clank: cannot record this resume as awaiting its check-in: {e:#}");
        }
        if let Some(attempt) = &attempt {
            crate::agent_store::arm_start(&repo, &label, attempt).context(
                "cannot record this start as awaiting its check-in, so nothing was launched",
            )?;
        }
        exec(composed, workdir).inspect_err(|error| {
            if let Some(attempt) = &attempt
                && let Err(e) = crate::agent_store::fail_start(
                    &repo,
                    &label,
                    &attempt.id,
                    &format!("{error:#}"),
                )
            {
                eprintln!("clank: cannot record that this start failed: {e:#}");
            }
        })
    })
    .map(|()| None)
}

/// Whether a start of `tool` checks in from its own launch, so silence
/// past its window is a failure: Claude's SessionStart runs in its
/// launch's process tree at startup and at resume. Codex's has no recorded
/// receipt (docs/harness-support.toml), and the other tools bind before
/// their launch or not from a SessionStart.
pub(crate) fn checks_in_at_start(tool: Tool) -> bool {
    tool == Tool::Claude
}

/// The start this process is about to become: `tool` in `repo`, expecting
/// its session in `store`, resuming `resumes` if it resumes one. Exec keeps
/// this process's pid and birth, which are then the tool's.
fn launched_attempt(
    repo: &Path,
    tool: Tool,
    store: &super::setup::LaunchStore,
    resumes: Option<clank_core::SessionId>,
    now: time::OffsetDateTime,
) -> anyhow::Result<crate::agent_store::StartAttempt> {
    let mut attempt = crate::agent_store::StartAttempt::new(tool, repo, now)?;
    attempt.home = Some(store.home.clone());
    attempt.store = Some(store.store().to_path_buf());
    attempt.resumes = resumes;
    let pid = std::process::id() as i32;
    attempt.process = Some(crate::agent_store::StartProcess {
        pid,
        birth: crate::proc_identity::token_for(pid),
    });
    Ok(attempt)
}

/// A real start runs in a git repository: one is created where `repo`, the
/// directory the start was asked to run in and whose roster names the
/// agent, is in none. A repository around it, or one that cannot be told
/// apart from none, is never covered by a new one.
fn ensure_repository(repo: &Path) -> anyhow::Result<()> {
    use crate::git_io::Discovery;
    match crate::git_io::discover(repo) {
        Discovery::WorkTree(_) => Ok(()),
        Discovery::Absent => {
            crate::git_plumbing::init_repo(repo).with_context(|| {
                format!(
                    "{} is not a git repository, and one could not be created there",
                    repo.display()
                )
            })?;
            eprintln!(
                "clank: {} was not a git repository; created one there",
                repo.display()
            );
            Ok(())
        }
        Discovery::Bare(dir) => anyhow::bail!(
            "{} is inside the bare repository {}; an agent starts in a work tree",
            repo.display(),
            dir.display()
        ),
        Discovery::Failed(why) => anyhow::bail!(
            "whether {} is in a git repository cannot be told ({why}), so none was created \
             over it; repair it and start again",
            repo.display()
        ),
    }
}

/// Whether the last resume of the bound session never checked in, so this
/// start forgets it: its marker is at least
/// [`crate::agent_store::CHECK_IN_WITHIN`] old, and nobody holds it.
/// A policy, not proof the conversation is gone.
fn never_checked_in(
    marker: Option<&clank_core::agent_config::ResumePending>,
    now: time::OffsetDateTime,
    holder: &Holder,
) -> bool {
    *holder == Holder::Nobody && crate::agent_store::resume_unconfirmed(marker, now)
}

/// The bootstrap launch that replaces `session`, judged
/// [`never_checked_in`]. The judgment is re-made under the agent's lock
/// as the binding is cleared; if anything changed since, nothing is
/// cleared and nothing launches.
fn start_fresh_after_unconfirmed(
    repo: &Path,
    label: &AgentLabel,
    desc: &AgentDescription,
    session: &Session,
    now: time::OffsetDateTime,
) -> anyhow::Result<ComposedLaunch> {
    let id = session.id.as_str();
    if !crate::agent_store::release_unconfirmed_resume(repo, label, &session.id, now)? {
        anyhow::bail!(
            "`{label}`'s Claude session {id} changed while this start judged it never started, \
             so it was kept; run `clank agent start {label}` again"
        );
    }
    eprintln!(
        "`{label}`'s Claude session {id} never started (no check-in from its last resume); \
         starting a fresh one"
    );
    compose_bootstrap_launch(repo, label, desc)
}

/// Consume the fork intent, then hand over to `run`. The launched process
/// owns the orientation once exec replaces this one; an exec that returns
/// launched nothing, so the intent is put back for the next start.
fn launch_consuming_fork(
    repo: &Path,
    label: &AgentLabel,
    consume: bool,
    run: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let taken = if consume {
        crate::cli::fork::take_fork_spec(repo, label)?
    } else {
        None
    };
    run().inspect_err(|_| {
        if let Some(spec) = &taken {
            let _ = crate::cli::fork::save_fork_spec(repo, label, spec);
        }
    })
}

/// The profile's args, plus what every launch of `tool` must carry.
/// Codex gets `--no-daemon`: in the shared app-server daemon its hooks
/// and shell commands inherit the environment of whichever pane first
/// started the daemon, `CLANK_AGENT` included, and so read as that
/// pane's agent (an-inherited-agent-name-is-not-an-identity).
fn launch_args(tool: Tool, launch: Option<&LaunchConfig>) -> Vec<String> {
    let mut args = launch.map(|l| l.args.clone()).unwrap_or_default();
    if tool == Tool::Codex && !args.iter().any(|a| a == CODEX_NO_DAEMON) {
        args.push(CODEX_NO_DAEMON.into());
    }
    args
}

const CODEX_NO_DAEMON: &str = "--no-daemon";

pub(crate) fn launch_program(tool: Tool, launch: Option<&LaunchConfig>) -> String {
    launch
        .and_then(|l| l.command.clone())
        .unwrap_or_else(|| tool.as_str().to_string())
}

/// The file a launch of `tool` under `launch` would exec from `repo`, the
/// launch's working directory: its program found on the launch's own
/// `PATH` (the profile's, over the inherited one), a relative program
/// with a directory taken from `repo`, as the exec itself resolves them.
pub(crate) fn launch_executable(
    tool: Tool,
    launch: Option<&LaunchConfig>,
    repo: &Path,
) -> Option<PathBuf> {
    let env = tool_env(tool, launch);
    let path = env
        .get("PATH")
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"));
    which::which_in(launch_program(tool, launch), path, repo).ok()
}

/// `claude attach <short id>` and nothing else: `attach` is a
/// subcommand, and the profile's args belong to the process that is
/// already running with them. Attaching to an existing background session
/// requires agent view, even when ordinary Claude launches disable it.
fn compose_attach_launch(
    tool: Tool,
    label: &AgentLabel,
    launch: Option<&LaunchConfig>,
    short_id: &str,
) -> ComposedLaunch {
    let mut env_overrides = launch_env(tool, label, launch);
    if tool == Tool::Claude {
        env_overrides.insert(DISABLE_AGENT_VIEW.into(), "0".into());
    }
    ComposedLaunch {
        program: launch_program(tool, launch),
        args: vec!["attach".into(), short_id.into()],
        env_overrides,
        env_unset: Default::default(),
    }
}

/// Grok's folder-trust prompt is bypassed per-launch: `--trust` ("trust
/// this folder and persist the decision", hidden from --help but real
/// in 0.2.93) persists the cwd into grok's own trust store — no config
/// surgery, and the composed argv shows it honestly in `--print`
/// (grok-first-class). No-op for other tools.
fn push_grok_trust(tool: Tool, args: &mut Vec<String>) {
    if tool == Tool::Grok {
        args.push("--trust".into());
    }
}

/// agy's per-session trust of the workspace it launches in
/// ([`super::agy_launch::trust`]). No-op for other tools.
fn push_agy_trust(tool: Tool, args: &mut Vec<String>, workspace: &Path) {
    if tool == Tool::Agy {
        super::agy_launch::trust(args, workspace);
    }
}

/// The pre-exec trust step of a codex launch: it records the MAIN repo root
/// (codex's prompt applies trust to the repository root, so it covers
/// every worktree under it) as trusted. Claude has its own JSON trust step;
/// other providers do not write Codex configuration.
fn pre_launch_codex_trust(repo: &Path, codex_root: &Path) -> anyhow::Result<()> {
    let root = crate::cli::fork::main_repo_root(repo)
        .context("cannot resolve the main repo root for codex trust")?;
    if ensure_codex_project_trust(codex_root, &root).with_context(|| {
        format!(
            "cannot record codex trust for {} in {}; check this profile's permissions and \
             retry `clank agent start`",
            root.display(),
            codex_root.join("config.toml").display()
        )
    })? {
        eprintln!(
            "clank: trusted {} in {}",
            root.display(),
            codex_root.join("config.toml").display()
        );
    }
    Ok(())
}

/// Record `root` as a trusted project in the selected Codex profile config.toml
/// — exactly the two-line table codex writes when the user answers Yes
/// to its trust prompt. NO-OP when the root already has ANY
/// `[projects."<root>"]` entry: an existing entry is a prior user
/// decision (possibly an explicit distrust) and is never overridden.
/// Appends at the end of the file (TOML table headers are
/// position-independent), preserving the existing content verbatim;
/// creates the file when absent (codex-trust-at-launch).
fn ensure_codex_project_trust(codex_root: &Path, root: &Path) -> anyhow::Result<bool> {
    std::fs::create_dir_all(codex_root)?;
    let canonical_root = dunce::canonicalize(codex_root)?;
    let _lock = super::setup::installation_lock(&canonical_root)?;
    let path = codex_root.join("config.toml");
    let existing = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(anyhow::Error::from(e).context(format!("reading `{}`", path.display())));
        }
    };
    let header = format!("[projects.\"{}\"]", root.display());
    if existing.contains(&header) {
        return Ok(false);
    }
    let mut out = existing;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!("\n{header}\ntrust_level = \"trusted\"\n"));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    super::setup::publish_asset(&path, out.as_bytes())?;
    Ok(true)
}

/// Find an agent's resolved `AgentDescription` in the registered
/// set, whether it's the master or a reviewer in either tier.
pub(super) fn find_in_set(
    set: &crate::cli::teams_config::RegisteredSet,
    label: &AgentLabel,
) -> Option<AgentDescription> {
    if &set.master == label {
        return Some(set.master_desc.clone());
    }
    set.members
        .iter()
        .find(|r| &r.label == label)
        .map(|r| r.desc.clone())
}

pub(crate) fn registered_labels(set: &crate::cli::teams_config::RegisteredSet) -> Vec<String> {
    let mut out = vec![set.master.as_str().to_string()];
    out.extend(set.members.iter().map(|r| r.label.as_str().to_string()));
    out
}

/// The configured or auto-mode prompt a launch of an existing session
/// carries.
fn start_prompt(
    desc: &AgentDescription,
    cfg: Option<&AgentConfig>,
    tool: Tool,
) -> anyhow::Result<Option<String>> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let auto_mode = crate::cli::team::resolve_effective_auto_mode(cfg, home.as_deref())?;
    Ok(resolve_initial_prompt(
        desc.initial_prompt.as_deref(),
        auto_mode,
        tool,
    ))
}

/// The launch of an agent with no bound session. OpenCode has no hook
/// to bind itself, so clank binds its session before the launch, which
/// resumes it.
///
/// OpenCode 2.1.4 does not create a session for `--session <id>` at
/// launch: its TUI looks the id up (a 404 in its log), opens with no
/// session, and creates one under the id only when a prompt is submitted,
/// so an idle agent's launch stored nothing
/// (`tests/fixtures/opencode-2.1.4-session.json`). So OpenCode creates the
/// session first ([`super::opencode_session::bind_created`]), and only the
/// id it returns is bound. A preview shows an id it neither creates nor
/// records.
///
/// A fork with no source session is the exception: it launches fresh
/// with the orientation prompt and binds later through `clank as`.
#[allow(clippy::too_many_arguments)]
fn compose_unbound_launch(
    repo: &Path,
    label: &AgentLabel,
    desc: &AgentDescription,
    cfg: Option<&AgentConfig>,
    superseded: Option<&Session>,
    fork: Option<&crate::cli::fork::ForkSpec>,
    print: bool,
    opencode: &dyn super::opencode_fork::Api,
) -> anyhow::Result<ComposedLaunch> {
    if let Some(spec) = fork {
        return Ok(compose_fork_launch(
            label,
            spec,
            desc,
            repo,
            &crate::agent_env::StoreCaller::Process,
        ));
    }
    if desc.tool != Tool::OpenCode {
        return compose_bootstrap_launch(repo, label, desc);
    }
    let session = if print {
        preview_opencode_session()
    } else {
        super::opencode_session::bind_created(
            repo,
            label,
            &opencode_backend(repo, desc.launch.as_ref()),
            superseded,
            opencode,
        )?
    };
    Ok(compose_launch(
        repo,
        label,
        &session,
        desc.launch.as_ref(),
        start_prompt(desc, cfg, Tool::OpenCode)?.as_deref(),
    ))
}

fn preview_opencode_session() -> Session {
    Session {
        id: super::opencode_session::mint_session_id(),
        tool: Tool::OpenCode,
        updated_at: String::new(),
        transcript: None,
    }
}

/// The OpenCode an agent's pane runs under `launch`, in `repo`.
pub(crate) fn opencode_backend(
    repo: &Path,
    launch: Option<&LaunchConfig>,
) -> super::opencode_fork::Backend {
    super::opencode_fork::Backend {
        program: launch_program(Tool::OpenCode, launch),
        env: tool_env(Tool::OpenCode, launch),
        cwd: repo.to_path_buf(),
        server: super::opencode_fork::server_args(launch),
    }
}

/// The OpenCode session a start of `bound` resumes. Only OpenCode's store
/// saying it has no such session replaces it, with one OpenCode creates;
/// a store that cannot be read resumes it as it is. A preview replaces
/// nothing.
fn opencode_session_to_resume(
    repo: &Path,
    label: &AgentLabel,
    launch: Option<&LaunchConfig>,
    bound: &Session,
    print: bool,
    opencode: &dyn super::opencode_fork::Api,
) -> anyhow::Result<Session> {
    let backend = opencode_backend(repo, launch);
    if opencode.stored(&backend, bound.id.as_str()) != super::opencode_session::Stored::Missing {
        if !print {
            reannounce(opencode, &backend, label, &bound.id);
        }
        return Ok(bound.clone());
    }
    let gone = format!(
        "`{label}`'s OpenCode session {} is gone: OpenCode's store has no such session",
        bound.id.as_str()
    );
    if print {
        eprintln!("{gone}; a real start replaces it with a new one");
        return Ok(preview_opencode_session());
    }
    let session =
        super::opencode_session::bind_created(repo, label, &backend, Some(bound), opencode)?;
    eprintln!("{gone}; resuming {} in its place", session.id.as_str());
    Ok(session)
}

/// A resume is the retry route for a bound marker no plugin could arm on.
/// Failing to rewrite it launches anyway: the session is bound and resumes,
/// and the next start tries again.
fn reannounce(
    opencode: &dyn super::opencode_fork::Api,
    backend: &super::opencode_fork::Backend,
    label: &AgentLabel,
    session: &clank_core::ids::SessionId,
) {
    match super::opencode_session::reannounce_pending(opencode, backend, label, session) {
        Ok(true) => eprintln!(
            "`{label}`'s OpenCode session {} was never armed on; OpenCode is told again \
             that it is bound",
            session.as_str()
        ),
        Ok(false) => {}
        Err(
            super::opencode_fork::CallError::Refused(e)
            | super::opencode_fork::CallError::Unknown(e),
        ) => eprintln!(
            "clank: cannot tell OpenCode again that `{label}` is bound to {}: {e:#}",
            session.as_str()
        ),
    }
}

/// Bootstrap launch: a registered agent has no bound session in this
/// repo and its tool binds the session itself once it runs.
fn compose_bootstrap_launch(
    repo: &Path,
    label: &AgentLabel,
    desc: &AgentDescription,
) -> anyhow::Result<ComposedLaunch> {
    let program = desc
        .launch
        .as_ref()
        .and_then(|l| l.command.clone())
        .unwrap_or_else(|| desc.tool.as_str().to_string());

    let mut args = launch_args(desc.tool, desc.launch.as_ref());
    if desc.tool == Tool::Grok {
        args.extend(["--cwd".to_string(), repo.to_string_lossy().into_owned()]);
    }
    push_pin(desc.tool, desc.launch.as_ref(), &mut args);
    push_grok_trust(desc.tool, &mut args);
    push_agy_trust(desc.tool, &mut args, repo);
    let name = session_display_name(repo, label);
    set_session_name(desc.tool, &mut args, &name);
    push_prompt(
        desc.tool,
        &mut args,
        name_led_prompt(desc.tool, &name, bootstrap_prompt(desc.tool, label)),
    );

    Ok(ComposedLaunch {
        program,
        args,
        env_overrides: launch_env(desc.tool, label, desc.launch.as_ref()),
        env_unset: Default::default(),
    })
}

/// Launch a FORKED copy of a source session (clank fork): every
/// tool forks cleanly — `claude --resume <src> --fork-session`
/// mints a diverged session; `codex fork -C <worktree> <src>
/// [prompt]` likewise; `opencode --session <src> --fork` branches
/// under a fresh `ses_` id (verified live, opencode-agent-tool M2).
/// `worktree` is this agent's resolved repo (the fork dest).
/// codex's `-C/--cd` is REQUIRED: forking a session whose recorded
/// cwd differs from the launch cwd otherwise makes codex
/// interactively prompt "Choose working directory…" every time
/// (fork-codex-cd-flag); naming the worktree explicitly skips that
/// picker. claude takes the cwd from the pane and doesn't prompt.
/// The orientation prompt rides in each tool's prompt slot
/// ([`push_prompt`]).
fn compose_fork_launch(
    label: &AgentLabel,
    spec: &crate::cli::fork::ForkSpec,
    desc: &AgentDescription,
    worktree: &Path,
    caller: &dyn crate::agent_env::Ambient,
) -> ComposedLaunch {
    // A preview must describe the preparation owner, never print an
    // interactive fork command that would misplace the child.
    if spec.tool == Tool::Grok || spec.prepares_child() {
        return compose_preparation_preview(worktree, label);
    }
    let program = desc
        .launch
        .as_ref()
        .and_then(|l| l.command.clone())
        .unwrap_or_else(|| spec.tool.as_str().to_string());
    let mut args = launch_args(spec.tool, desc.launch.as_ref());
    // Boundary TWO. The seed was validated when the fork was built,
    // but a transcript can be deleted in between, and `--resume` on a
    // dead one exits immediately with no pane and no error. Re-probe
    // here so the guarantee holds at the moment it matters. `None`
    // (unprobeable) still resumes — it is not evidence of absence.
    let live = match &spec.from_session {
        Some(sid) => {
            let store = crate::session_probe::store_root(
                &spec.tool,
                desc.launch.as_ref(),
                worktree,
                caller,
            );
            crate::session_probe::session_jsonl_exists(&spec.tool, sid, store.as_deref())
                != Some(false)
        }
        None => true,
    };
    let from_session = if live {
        spec.from_session.clone()
    } else {
        None
    };
    if !live {
        eprintln!(
            "warning: forked session is gone — starting a fresh session with the \
             fork's orientation prompt"
        );
    }
    match (&from_session, spec.tool) {
        (Some(sid), Tool::Claude) => {
            args.push("--resume".into());
            args.push(sid.clone());
            args.push("--fork-session".into());
        }
        (Some(sid), Tool::Codex) => {
            args.push("fork".into());
            args.push("-C".into());
            args.push(worktree.display().to_string());
            args.push(sid.clone());
        }
        (Some(_), Tool::Grok | Tool::OpenCode | Tool::Agy) => {
            unreachable!("composed through preparation above")
        }
        // No source session to fork (fork-robustness): launch a FRESH
        // session — same shape as the bootstrap launch, but carrying
        // the fork's orientation prompt instead of the bare bind hint.
        (None, _) => {}
    }
    push_pin(spec.tool, desc.launch.as_ref(), &mut args);
    push_grok_trust(spec.tool, &mut args);
    push_agy_trust(spec.tool, &mut args, worktree);
    // Named for the FORK's worktree, not the source's. A forked
    // session otherwise keeps whatever name it was copied from, which
    // is the one name guaranteed to be wrong — and for the derived
    // tools the orientation prompt opens with "You are `x` in clone
    // …", putting the fork name mid-string, exactly where a truncated
    // title cuts it off.
    let name = session_display_name(worktree, label);
    set_session_name(spec.tool, &mut args, &name);
    push_prompt(
        spec.tool,
        &mut args,
        name_led_prompt(spec.tool, &name, spec.prompt.clone()),
    );
    ComposedLaunch {
        program,
        args,
        env_overrides: launch_env(spec.tool, label, desc.launch.as_ref()),
        env_unset: Default::default(),
    }
}

fn compose_preparation_preview(repo: &Path, label: &AgentLabel) -> ComposedLaunch {
    ComposedLaunch {
        program: "clank".into(),
        args: vec![
            "agent".into(),
            "start".into(),
            label.as_str().into(),
            "--repo".into(),
            repo.to_string_lossy().into_owned(),
        ],
        env_overrides: BTreeMap::new(),
        env_unset: Default::default(),
    }
}

fn compose_prepared_grok(
    repo: &Path,
    label: &AgentLabel,
    desc: &AgentDescription,
    prepared: &super::grok_launch::Prepared,
) -> ComposedLaunch {
    let mut args = desc
        .launch
        .as_ref()
        .map(|l| l.args.clone())
        .unwrap_or_default();
    args.extend([
        if prepared.resume {
            "--resume".into()
        } else {
            "--session-id".into()
        },
        prepared.id.clone(),
        "--cwd".into(),
        repo.to_string_lossy().into_owned(),
    ]);
    push_pin(Tool::Grok, desc.launch.as_ref(), &mut args);
    push_grok_trust(Tool::Grok, &mut args);
    let name = session_display_name(repo, label);
    push_prompt(
        Tool::Grok,
        &mut args,
        name_led_prompt(Tool::Grok, &name, prepared.prompt.clone()),
    );
    let mut env = launch_env(Tool::Grok, label, desc.launch.as_ref());
    // The prepared child is known: pin detection as well as provider argv.
    // This overrides any stale identity supplied by the launch profile.
    for key in crate::agent_env::SESSION_IDENTITY_VARS {
        env.remove(*key);
    }
    env.insert(
        crate::agent_env::ENV_CLANK_AGENT.into(),
        label.as_str().into(),
    );
    env.insert(
        crate::agent_env::ENV_GROK_SESSION.into(),
        prepared.id.clone(),
    );
    ComposedLaunch {
        program: launch_program(Tool::Grok, desc.launch.as_ref()),
        args,
        env_overrides: env,
        env_unset: Default::default(),
    }
}

/// The fork intent whose prepared child `session` is. Kept until a launch
/// is about to exec, so a child bound by a start whose exec failed still
/// gets its orientation.
fn unlaunched_child(
    repo: &Path,
    label: &AgentLabel,
    session: &Session,
) -> anyhow::Result<Option<crate::cli::fork::ForkSpec>> {
    Ok(
        crate::cli::fork::load_fork_spec(repo, label)?.filter(|spec| {
            spec.tool == session.tool
                && spec.prepares_child()
                && spec
                    .fork_request
                    .as_ref()
                    .and_then(|i| i.child_id.as_deref())
                    == Some(session.id.as_str())
        }),
    )
}

/// The prepared child, launched as an ordinary bound resume carrying the
/// fork's orientation prompt.
fn compose_prepared_opencode(
    repo: &Path,
    label: &AgentLabel,
    desc: &AgentDescription,
    superseded: Option<&Session>,
    spec: &crate::cli::fork::ForkSpec,
    api: &dyn super::opencode_fork::Api,
) -> anyhow::Result<ComposedLaunch> {
    let launch = desc.launch.as_ref();
    let backend = opencode_backend(repo, launch);
    let session = super::opencode_fork::prepare(repo, label, &backend, superseded, api)?;
    Ok(compose_launch(
        repo,
        label,
        &session,
        launch,
        Some(&spec.prompt),
    ))
}

/// [`compose_prepared_opencode`] for agy.
async fn compose_prepared_agy(
    repo: &Path,
    label: &AgentLabel,
    desc: &AgentDescription,
    superseded: Option<&Session>,
    spec: &crate::cli::fork::ForkSpec,
    acp: &dyn super::agy_fork::Acp,
) -> anyhow::Result<ComposedLaunch> {
    let launch = desc.launch.as_ref();
    let backend = agy_backend(repo, launch);
    let session = super::agy_fork::prepare(repo, label, &backend, superseded, acp).await?;
    Ok(compose_launch(
        repo,
        label,
        &session,
        launch,
        Some(&spec.prompt),
    ))
}

/// What a real start does before it launches a prepared child.
fn preparation_note(spec: &crate::cli::fork::ForkSpec, repo: &Path) -> String {
    let source = spec.from_session.as_deref().unwrap_or_default();
    if spec.tool == Tool::OpenCode {
        format!(
            "OpenCode fork: fork {source} with session.fork, move the child into {} and \
             confirm it there, then bind and launch it; preview makes no API call and no write",
            repo.display()
        )
    } else {
        format!(
            "agy fork: fork {source} into {} with `agy acp`'s session/fork, then bind and \
             launch the child; preview makes no call and no write",
            repo.display()
        )
    }
}

/// The agy an agent's pane runs under `launch`, in `repo`.
pub(crate) fn agy_backend(repo: &Path, launch: Option<&LaunchConfig>) -> super::agy_fork::Backend {
    let mut env = tool_env(Tool::Agy, launch);
    let caller = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(home) = crate::session_probe::store_home(launch, repo, caller.as_deref()) {
        env.insert("HOME".into(), home.to_string_lossy().into_owned());
    }
    super::agy_fork::Backend {
        program: launch_program(Tool::Agy, launch),
        env,
        cwd: repo.to_path_buf(),
    }
}

/// Append the launch prompt in the tool's own dialect: opencode's
/// TUI positional is a PROJECT PATH (a prompt there would be read as
/// a directory), so its prompt rides behind `--prompt`; agy's rides
/// behind its interactive-prompt flag; every other tool takes the
/// trailing positional.
fn push_prompt(tool: Tool, args: &mut Vec<String>, prompt: String) {
    match tool {
        Tool::OpenCode => args.push("--prompt".into()),
        Tool::Agy => args.push(super::agy_launch::PROMPT_FLAG.into()),
        Tool::Claude | Tool::Codex | Tool::Grok => {}
    }
    args.push(prompt);
}

/// The display name a session should carry: the worktree (or repo)
/// directory it belongs to, then the agent label.
///
/// The directory alone was the literal ask, but several agents share
/// one worktree, so it collides across the master and every reviewer
/// there — and an undistinguishable session list is the complaint
/// being fixed. Leading with the place keeps the ask; the label makes
/// it answer the question.
pub(super) fn session_display_name(repo: &Path, label: &AgentLabel) -> String {
    let place = repo
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| repo.to_string_lossy().into_owned());
    format!("{place} · {}", label.as_str())
}

/// Set the session name where the tool accepts one outright.
///
/// Only `claude` does (`-n, --name`, top level, so it applies to the
/// interactive launch). Passed on EVERY launch including resume: with
/// no way to read a session's current name back, "set it once" would
/// leave every session created before this permanently mis-titled,
/// which is the reported problem.
fn set_session_name(tool: Tool, args: &mut Vec<String>, name: &str) {
    if tool == Tool::Claude {
        args.push("-n".into());
        args.push(name.to_string());
    }
}

/// Lead the prompt with the name for tools that DERIVE a title from
/// the opening message.
///
/// `opencode` has `--title` only on its non-interactive `run`, and
/// `codex` has no launch-time flag at all — both summarise the first
/// message instead, which opencode's own flag doc states: "uses
/// truncated prompt if no value provided". Since clank writes that
/// message, the name is still clank-driven; nothing here asks the
/// agent to name itself.
///
/// The tool decides the final string, so this SHAPES a derived title
/// rather than setting one.
fn name_led_prompt(tool: Tool, name: &str, prompt: String) -> String {
    if tool == Tool::Claude {
        prompt
    } else {
        format!("{name} — {prompt}")
    }
}

/// Seed prompt for the bootstrap launch — PINNED strings, asserted
/// with `assert_eq!`, so a wording tweak fails a test deliberately.
///
/// A first turn has to END for the Stop hook to park, so every tool
/// gets a prompt. What it says depends on who binds the session: a
/// tool with a SessionStart hook clank installs (claude, codex, agy) binds
/// itself from `CLANK_AGENT` before this prompt is even read
/// (a-session-binds-itself-at-start), and clank binds an OpenCode
/// session before launching it, so the prompt only opens the turn;
/// Grok still has to be asked.
pub(super) fn bootstrap_prompt(tool: Tool, label: &AgentLabel) -> String {
    match tool {
        Tool::Claude | Tool::Codex | Tool::OpenCode | Tool::Agy => "Session started.".to_string(),
        Tool::Grok => format!("Run `clank as {}` to bind this session.", label.as_str()),
    }
}

/// The environment a launched tool runs under: the tool's defaults,
/// the profile's overrides, and — last, so nothing can override it —
/// the label this process tree IS. `exec_composed` scrubs every
/// inherited identity var first, so this is never a parent's label
/// leaking through; hooks inherit it and bind the session to it
/// (a-session-binds-itself-at-start).
fn launch_env(
    tool: Tool,
    label: &AgentLabel,
    launch: Option<&LaunchConfig>,
) -> std::collections::BTreeMap<String, String> {
    let mut env = tool_env(tool, launch);
    if tool == Tool::Grok {
        // Grok profiles cannot override the launch's session ownership.
        for key in crate::agent_env::SESSION_IDENTITY_VARS {
            env.remove(*key);
        }
    }
    env.insert(
        crate::agent_env::ENV_CLANK_AGENT.to_string(),
        label.as_str().to_string(),
    );
    env
}

/// The environment `tool` runs under for `launch`, before any identity:
/// the tool's defaults with the profile's env over them, and for OpenCode
/// its config content with the idle unload disabled
/// ([`super::opencode_launch`]). Every OpenCode process clank starts, the
/// pane and each `opencode api` call, takes this, since whichever starts
/// OpenCode's server decides its config.
pub(crate) fn tool_env(
    tool: Tool,
    launch: Option<&LaunchConfig>,
) -> std::collections::BTreeMap<String, String> {
    let mut env = tool_env_defaults(tool);
    env.extend(launch.map(|l| l.env.clone()).unwrap_or_default());
    if tool == Tool::OpenCode {
        super::opencode_launch::keep_location_loaded(
            &mut env,
            super::opencode_launch::inherited_config_content(),
        );
    }
    env
}

/// Env defaults a tool's launch always carries; `launch.env` merges
/// OVER these, so a user can override. opencode: its claude-compat
/// scan surfaces ~/.claude/skills AND wins the name dedupe, so the
/// claude-flavored role skills (which teach background-wait arming —
/// the wrong loop for a plugin-driven tool) would shadow the
/// opencode-composed copies setup installs to
/// ~/.config/opencode/skills. Disabling the scan gives opencode the
/// same per-tool skill model codex and grok already have.
///
/// claude: agent view's daemon moves a running conversation into a
/// background worker and keeps a warm spare Claude in the agent's
/// directory, carrying its `CLANK_AGENT`; the spare's SessionStart then
/// takes the agent's binding though it never takes a turn
/// (clank-agents-run-without-agent-view).
fn tool_env_defaults(tool: Tool) -> std::collections::BTreeMap<String, String> {
    let mut env = std::collections::BTreeMap::new();
    match tool {
        Tool::OpenCode => {
            env.insert("OPENCODE_DISABLE_CLAUDE_CODE_SKILLS".into(), "1".into());
        }
        Tool::Claude => {
            env.insert(DISABLE_AGENT_VIEW.into(), "1".into());
        }
        Tool::Codex | Tool::Grok | Tool::Agy => {}
    }
    env
}

const DISABLE_AGENT_VIEW: &str = "CLAUDE_CODE_DISABLE_AGENT_VIEW";

/// Composed launch line: executable + argv + the variables set over the
/// inherited environment and those removed from it, which never overlap.
#[derive(Debug, Clone)]
struct ComposedLaunch {
    program: String,
    args: Vec<String>,
    env_overrides: std::collections::BTreeMap<String, String>,
    env_unset: std::collections::BTreeSet<String>,
}

/// Default `initial_prompt` for CLAUDE/CODEX/OPENCODE when
/// `auto_mode == On` and the declaration's `initial_prompt` field is
/// unset. Verbatim per `agent-start-initial-prompt` Phase 3:
/// - Triggers turn-end with minimum surface (a one-line ack).
/// - Does NOT instruct the agent to run `clank wait` itself (an
///   orchestrator reacts to the turn ending: claude/codex via their
///   stop hook, opencode via the clank plugin's settled-execution
///   handler — opencode-agent-tool M1; a wait instruction here
///   would double-trigger). Grok and agy use a native background handoff
///   and get [`DEFAULT_AUTO_PROMPT_GROK`] and [`DEFAULT_AUTO_PROMPT_AGY`]
///   instead.
/// - Does NOT expose orchestration internals (no "stop hook",
///   no "work loop") — agent only learns contextual location.
///
/// Test `resolve_initial_prompt_uses_default_when_auto_on_and_declaration_unset`
/// asserts on this string with `assert_eq!`, so a tweak fails
/// the test deliberately.
pub(super) const DEFAULT_AUTO_PROMPT: &str = "Session resumed.";

/// A first/resumed turn reaches the native Stop guard before arming. Subsequent
/// completion turns re-arm the canonical command through the installed skill.
pub(super) const DEFAULT_AUTO_PROMPT_GROK: &str = "Session resumed. End your turn so the \
    native Clank Stop guard can check whether your wait is registered. If it requests arming, run \
    `clank wait` with run_terminal_command and block_until_ms: 0. Keep exactly one \
    background wait; cancel an existing task before replacing it.";

/// agy runs no SessionStart on a resumed conversation, so the launch's own
/// turn reaches the Stop hook that asks for the wait; arming before it
/// could race the wait's registration into a second one.
pub(super) const DEFAULT_AUTO_PROMPT_AGY: &str = "Session resumed. End your turn now, without \
    running anything: clank's Stop hook asks you to arm your background `clank wait` when you \
    have none, and says how.";

/// Resolve the initial prompt for an agent-start invocation.
///
/// Three-input policy:
/// - `declaration`: `AgentDescription.initial_prompt` from the
///   resolved registered set. `Some("")` means "explicitly
///   disable" — falls back to None, NOT Some("") through. Lets a
///   user with auto_mode=On opt out of the prompt without
///   disabling auto_mode itself.
/// - `auto_mode`: per-machine preference from the agent skeleton.
///   When On, supplies the [`DEFAULT_AUTO_PROMPT`] fallback.
/// - Returns the resolved prompt or None.
pub(super) fn resolve_initial_prompt(
    declaration: Option<&str>,
    auto_mode: AutoMode,
    tool: Tool,
) -> Option<String> {
    if let Some(s) = declaration {
        if s.is_empty() {
            return None;
        }
        return Some(s.to_string());
    }
    if auto_mode == AutoMode::On {
        // Tool-aware: for claude/codex the STOP HOOK orchestrates
        // after the ack (a `clank wait` instruction here would
        // double-trigger); Grok reaches its fast native Stop guard.
        // Background completion, rather than Stop, carries delivered work.
        return Some(match tool {
            Tool::Grok => DEFAULT_AUTO_PROMPT_GROK.to_string(),
            Tool::Agy => DEFAULT_AUTO_PROMPT_AGY.to_string(),
            Tool::Claude | Tool::Codex => DEFAULT_AUTO_PROMPT.to_string(),
            // The plugin arms OpenCode's wait when its session is created
            // or first seen idle; an acknowledgement would only spend a
            // model turn.
            Tool::OpenCode => return None,
        });
    }
    None
}

fn compose_launch(
    repo: &Path,
    label: &AgentLabel,
    session: &Session,
    launch: Option<&LaunchConfig>,
    initial_prompt: Option<&str>,
) -> ComposedLaunch {
    let tool = session.tool;
    let program = launch_program(tool, launch);

    let session_restore = session_restore_args(tool, session.id.as_str(), repo);

    let mut args = launch_args(tool, launch);
    args.extend(session_restore);
    push_pin(tool, launch, &mut args);
    push_grok_trust(tool, &mut args);
    push_agy_trust(tool, &mut args, repo);
    let name = session_display_name(repo, label);
    set_session_name(tool, &mut args, &name);
    if let Some(prompt) = initial_prompt {
        push_prompt(
            tool,
            &mut args,
            name_led_prompt(tool, &name, prompt.to_string()),
        );
    }

    let mut env_overrides = launch_env(tool, label, launch);
    if tool == Tool::Grok {
        env_overrides.insert(
            crate::agent_env::ENV_GROK_SESSION.into(),
            session.id.as_str().into(),
        );
    }
    if tool == Tool::OpenCode {
        // The resume path knows the exact session at composition time;
        // the plugin arms its bootstrap wait for THIS identity only.
        // Fork launches omit it — their id is minted later.
        env_overrides.insert(
            crate::agent_env::ENV_CLANK_BOOTSTRAP_SESSION.to_string(),
            session.id.as_str().to_string(),
        );
    }

    ComposedLaunch {
        program,
        args,
        env_overrides,
        env_unset: Default::default(),
    }
}

/// Tool-specific session-restore suffix. Goes AFTER `launch.args`
/// so codex's `resume` subcommand doesn't capture them (see Phase
/// B step 3 of the plan). The initial prompt (when present) is
/// appended by [`compose_launch`] AFTER this suffix — for codex
/// that means the prompt is the final positional, AFTER `--cd
/// <repo>` (clap parses options + positionals independently, so
/// the option/positional ordering is flexible).
fn session_restore_args(tool: Tool, session_id: &str, repo: &Path) -> Vec<String> {
    match tool {
        Tool::Claude => vec!["--resume".into(), session_id.into()],
        Tool::Codex => vec![
            "resume".into(),
            session_id.into(),
            "--cd".into(),
            repo.to_string_lossy().into_owned(),
        ],
        // Grok resumes a session already validated in this cwd. The flag
        // alone cannot relocate a saved session from another directory.
        Tool::Grok => vec![
            "--resume".into(),
            session_id.into(),
            "--cwd".into(),
            repo.to_string_lossy().into_owned(),
        ],
        // Per `opencode run --help`: `-s/--session <id>` continues a
        // session; the M1 spike verifies the TUI accepts the same
        // (opencode-agent-tool M0 — full start/resume is M2).
        Tool::OpenCode => vec!["--session".into(), session_id.into()],
        Tool::Agy => super::agy_launch::resume_args(session_id),
    }
}

/// Print the composed launch: shell-quoted argv on stdout, env
/// diff on stderr. Used by `--print` for tests + zellij-style
/// introspection.
fn print_composed(c: &ComposedLaunch) {
    println!("{}", composed_line(c));
    for (k, v) in &c.env_overrides {
        eprintln!("env: {k}={v}");
    }
    for k in &c.env_unset {
        eprintln!("env: unset {k}");
    }
}

fn print_idle_unload(env: &BTreeMap<String, String>, launch: Option<&LaunchConfig>) {
    let (_, says) =
        super::opencode_launch::describe(env, &super::opencode_fork::server_args(launch));
    eprintln!("OpenCode idle unload: {says}");
}

/// The composed argv as one shell-quoted line a shell parses back to it.
fn composed_line(c: &ComposedLaunch) -> String {
    let mut line = shell_quote(&c.program);
    for a in &c.args {
        line.push(' ');
        line.push_str(&shell_quote(a));
    }
    line
}

/// The command a launch execs: its directory, and an environment that
/// does not INHERIT another agent's identity. Agent sessions export
/// their session vars to every shell, so a tool started from inside one
/// (or from a pane server that kept them) sees the parent's identity
/// and either dies in ConflictingSessions or silently binds as the
/// parent — observed live with opencode under a claude shell
/// (opencode-agent-tool M1). Each tool re-exports its own identity to
/// its children, so scrubbing is always safe. Profile env follows; Grok
/// composition removes foreign identity overrides and pins a known
/// child's own ID.
fn launch_spec(c: &ComposedLaunch, repo: Option<&Path>) -> crate::proc_run::Spec {
    use crate::proc_run::{Identity, Out, Spec, Stdin};
    let spec = c
        .env_unset
        .iter()
        .fold(Spec::new(&c.program), |spec, var| spec.env_remove(var))
        .args(&c.args)
        .identity(Identity::ScrubInherited)
        .envs(&c.env_overrides)
        .stdin(Stdin::Inherit)
        .stdout(Out::Inherit)
        .stderr(Out::Inherit);
    match repo {
        Some(repo) => spec.cwd(repo),
        None => spec,
    }
}

fn exec_composed(c: ComposedLaunch, repo: Option<&Path>) -> anyhow::Result<()> {
    let err = crate::proc_run::exec(launch_spec(&c, repo));
    Err(anyhow::anyhow!("failed to exec `{}`: {err}", c.program))
}

// ── clank agent add / make-master / remove ────────────────
//
// The repo's `agents` IS the roster. `agent add` is ONE step
// (definition + role). Two modes (the library is `team agent`):
//   - repo `--tool`: define a fresh agent inline → insert a
//     RosterAgent with the `--review` role;
//   - repo by-name (no `--tool`): copy a description from the
//     user-scope library → insert a RosterAgent with the role.
// Per-agent files hold only machine state (session / auto_mode /
// wake sources) — never declaration.

/// `clank agent add <label> [--tool ...] [--review ...]`
/// — thin shell: parse the label + role, build the launch profile,
/// dispatch to the matching `pub` core by scope/tool.
fn add(args: AgentAddArgs) -> anyhow::Result<()> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    add_with_home(args, home.as_deref())
}

/// [`add`] with `$HOME` passed in.
fn add_with_home(args: AgentAddArgs, home: Option<&Path>) -> anyhow::Result<()> {
    let label = AgentLabel::parse(&args.label)
        .map_err(|e| anyhow::anyhow!("invalid agent label `{}`: {e}", args.label))?;
    let role = args.review.map_or(NewRole::Default, |kind| {
        NewRole::Given(ReviewKind::from(kind).into())
    });

    let repo = resolve_repo(args.repo.as_deref())?;
    match args.tool {
        // Inline definition: a fresh agent built from CLI flags.
        Some(tool) => {
            let launch = launch_from_add(&args)?;
            let desc = AgentDescription {
                tool: tool.into(),
                launch,
                initial_prompt: args.initial_prompt.clone(),
            };
            add_repo_roster_agent(&repo, &label, desc, role)?;
        }
        // By-name: copy the description from the user-scope library.
        None => add_by_name(
            &repo,
            home,
            &label,
            role,
            (args.model.clone(), args.effort.clone()),
        )?,
    }
    // No zellij projection here: the status TUI owns roster→pane
    // convergence (tui-zellij-pane-reconcile), so this command — like
    // every other roster write path — is a pure config mutation.
    if let Some(note) = pane_note(super::open_zellij::in_session(), &label) {
        eprintln!("{note}");
    }
    Ok(())
}

fn clone(args: AgentCloneArgs) -> anyhow::Result<()> {
    clone_with(args, crate::agent_env::StoreCaller::Process)
}

/// [`clone`] with `$HOME` passed in.
fn clone_with(
    args: AgentCloneArgs,
    caller: crate::agent_env::StoreCaller<'_>,
) -> anyhow::Result<()> {
    let from = AgentLabel::parse(&args.from)
        .map_err(|e| anyhow::anyhow!("invalid agent label `{}`: {e}", args.from))?;
    let name = AgentLabel::parse(&args.name)
        .map_err(|e| anyhow::anyhow!("invalid agent label `{}`: {e}", args.name))?;
    let repo = resolve_repo(args.repo.as_deref())?;
    clone_repo_agent_via(
        &repo,
        caller,
        &from,
        &name,
        args.review.map(ReviewKind::from),
        args.fresh,
        publish_entry,
    )
}

/// What an added agent's caller should expect of its pane. Without
/// it an agent sees an unbound roster entry and opens a pane by hand,
/// beside the one the TUI opens.
fn pane_note(in_zellij: bool, label: &AgentLabel) -> Option<String> {
    in_zellij.then(|| {
        format!(
            "the clank status TUI opens `{label}`'s pane on its own; \
             do not run `clank agent start {label}` or open a pane for it yourself",
            label = label.as_str()
        )
    })
}

// ── agent mutation cores ─────────────────────────────────────
//
// `pub`, env-free (explicit `home`/`repo`), args-free. Both
// `run()` and integration-test setup call these.

/// How a roster transition treats labels newly entering reviewer tiers.
/// Every repo-roster write must choose here; identity replacement is the
/// deliberate exception to historical gate preservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RosterTransitionPolicy {
    PreserveGate,
    RequireFreshReview,
}

#[derive(Debug, Clone)]
struct GateTarget {
    sha: clank_core::ids::CommitSha,
    /// Milestone fact for the one accepted plan's latest reviewable commit.
    touched_plan: bool,
    reviews: Vec<clank_core::wait::ReviewEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RosterStandIn {
    author: AgentLabel,
    sha: clank_core::ids::CommitSha,
    verdict: clank_core::Verdict,
}

fn added_expected_labels(
    before: &crate::agent_store::ReviewerTiers,
    after: &crate::agent_store::ReviewerTiers,
) -> BTreeSet<AgentLabel> {
    let mut added = BTreeSet::new();
    for (old, new) in [
        (&before.commit, &after.commit),
        (&before.plan, &after.plan),
        (&before.final_, &after.final_),
    ] {
        added.extend(new.iter().filter(|label| !old.contains(label)).cloned());
    }
    added
}

fn remove_labels(tiers: &mut crate::agent_store::ReviewerTiers, labels: &BTreeSet<AgentLabel>) {
    tiers.commit.retain(|label| !labels.contains(label));
    tiers.plan.retain(|label| !labels.contains(label));
    tiers.final_.retain(|label| !labels.contains(label));
}

fn add_label_from_after(
    tiers: &mut crate::agent_store::ReviewerTiers,
    after: &crate::agent_store::ReviewerTiers,
    label: &AgentLabel,
) {
    for (current, final_tier) in [
        (&mut tiers.commit, &after.commit),
        (&mut tiers.plan, &after.plan),
        (&mut tiers.final_, &after.final_),
    ] {
        if final_tier.contains(label) && !current.contains(label) {
            current.push(label.clone());
            current.sort();
        }
    }
}

fn gate_for_target(
    target: &GateTarget,
    tiers: &crate::agent_store::ReviewerTiers,
) -> clank_core::vocab::CommitGateState {
    clank_core::wait::compute_gate(
        &target.reviews,
        &tiers.commit,
        &tiers.plan,
        &tiers.final_,
        target.touched_plan,
    )
}

/// Pure gate-preservation planner. Removals and tier exits are already present
/// in `after`; new expected labels are added one at a time so each pending slot
/// is neutralised only when it would otherwise alter the baseline gate.
fn plan_roster_stand_ins(
    before: crate::agent_store::ReviewerTiers,
    after: crate::agent_store::ReviewerTiers,
    policy: RosterTransitionPolicy,
    target: Option<&mut GateTarget>,
) -> anyhow::Result<Vec<RosterStandIn>> {
    if policy == RosterTransitionPolicy::RequireFreshReview {
        return Ok(Vec::new());
    }

    let Some(target) = target else {
        return Ok(Vec::new());
    };
    let entrants = added_expected_labels(&before, &after);
    let mut current = after.clone();
    remove_labels(&mut current, &entrants);
    let mut stand_ins = Vec::new();

    for entrant in entrants {
        let expected_gate = gate_for_target(target, &current);
        add_label_from_after(&mut current, &after, &entrant);

        // A real (or earlier synthetic) verdict is historical evidence and
        // must never be replaced. Its own effect on the gate is legitimate.
        if target.reviews.iter().any(|review| review.author == entrant) {
            continue;
        }
        if gate_for_target(target, &current) == expected_gate {
            continue;
        }

        let verdict = [clank_core::Verdict::Continue, clank_core::Verdict::Finished]
            .into_iter()
            .find(|verdict| {
                target.reviews.push(clank_core::wait::ReviewEntry {
                    author: entrant.clone(),
                    verdict: *verdict,
                    // A verdict tried on for size, not one anyone
                    // wrote: it has no time.
                    at: None,
                });
                let preserves = gate_for_target(target, &current) == expected_gate;
                target.reviews.pop();
                preserves
            })
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "cannot preserve the gate for reviewer `{}` entering at {}",
                    entrant.as_str(),
                    target.sha.as_str()
                )
            })?;

        target.reviews.push(clank_core::wait::ReviewEntry {
            author: entrant.clone(),
            verdict,
            at: None,
        });
        stand_ins.push(RosterStandIn {
            author: entrant.clone(),
            sha: target.sha.clone(),
            verdict,
        });
    }
    Ok(stand_ins)
}

fn latest_gate_target(repo: &Path, state: &crate::repo_state::RepoState) -> Option<GateTarget> {
    use clank_core::wait::PlanStateLookup;
    let event = state
        .fold
        .active_plan
        .as_ref()?
        .state
        .commits
        .iter()
        .rev()
        .find(|event| event.touched_plan || event.touched_code)?;
    let lookup = crate::fs_plan_state_lookup::FsPlanStateLookup::new(repo, state.head.as_ref());
    Some(GateTarget {
        reviews: lookup.reviews_for(&event.sha),
        sha: event.sha.clone(),
        touched_plan: event.touched_plan,
    })
}

fn all_reviewable_shas(state: &crate::repo_state::RepoState) -> Vec<clank_core::ids::CommitSha> {
    let mut shas = Vec::new();
    if let Some(active) = &state.fold.active_plan {
        shas.extend(active.state.reviewable_shas());
    }
    shas.extend(state.fold.ad_hoc.iter().map(|event| event.sha.clone()));
    shas.sort();
    shas.dedup();
    shas
}

fn existing_feedback_path(
    repo: &Path,
    author: &AgentLabel,
    sha: &clank_core::ids::CommitSha,
) -> Option<PathBuf> {
    let dir = repo
        .join(".clank/agents")
        .join(author.as_str())
        .join("feedback");
    let full = dir.join(format!("{}.md", sha.as_str()));
    let short = dir.join(format!("{}.md", &sha.as_str()[..7.min(sha.as_str().len())]));
    [full, short].into_iter().find(|path| path.exists())
}

fn stand_in_body(verdict: clank_core::Verdict) -> String {
    let header = match verdict {
        clank_core::Verdict::Continue => "CONTINUE",
        clank_core::Verdict::Finished => "FINISHED",
        clank_core::Verdict::RequestChanges | clank_core::Verdict::Unmarked => {
            unreachable!("stand-ins are positive verdicts")
        }
    };
    format!(
        "{header} Synthetic roster stand-in; no review performed\n\n{}\n\
         This agent joined the review tier after the commit. Clank recorded\n\
         non-participation only to keep the already-reached gate from rewinding.\n\
         \n\
         The roster change produced this verdict, not a human judgment. If this\n\
         commit deserves a real review round, run `clank rereview` — it rewrites\n\
         the commit unchanged so every reviewer, this agent included, owes it a\n\
         fresh verdict.\n",
        clank_core::feedback_body::ROSTER_STAND_IN_MARKER
    )
}

fn write_stand_in_noclobber(
    repo: &Path,
    stand_in: &RosterStandIn,
    all_shas: &[clank_core::ids::CommitSha],
) -> anyhow::Result<Option<PathBuf>> {
    if existing_feedback_path(repo, &stand_in.author, &stand_in.sha).is_some() {
        return Ok(None);
    }
    let rel = crate::disk_format::feedback_path_wire(&stand_in.author, &stand_in.sha, all_shas);
    let path = repo.join(rel);
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("no parent for `{}`", path.display()))?;
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".clank-roster-stand-in-")
        .suffix(".md.tmp")
        .tempfile_in(parent)?;
    use std::io::Write;
    tmp.write_all(stand_in_body(stand_in.verdict).as_bytes())?;
    tmp.as_file_mut().sync_all()?;
    match tmp.persist_noclobber(&path) {
        Ok(_) => Ok(Some(path)),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
        Err(e) => Err(e.error.into()),
    }
}

/// Edit this repo's roster in one config transaction. When the roster
/// changes, the stand-ins the transition owes are written before the
/// config, so they land while their authors are still unexpected and
/// therefore gate-neutral; a failed config write removes the ones this
/// call created.
fn edit_roster<T>(
    repo: &Path,
    policy: RosterTransitionPolicy,
    edit: impl FnOnce(&mut RepoConfigFile) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    edit_roster_creating(repo, policy, |cfg, _| edit(cfg))
}

/// [`edit_roster`] for an edit that writes files of its own. Every path
/// it records in `created` (which did not exist before) is removed,
/// still under the config lock, when the roster is not written; a
/// recorded directory only if it is empty by then.
fn edit_roster_creating<T>(
    repo: &Path,
    policy: RosterTransitionPolicy,
    edit: impl FnOnce(&mut RepoConfigFile, &mut Vec<PathBuf>) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let created = std::cell::RefCell::new(Vec::new());
    crate::agent_store::repo_config::transact_or_undo(
        repo,
        |cfg| {
            let mut created = created.borrow_mut();
            let before = cfg.clone();
            let out = edit(cfg, &mut created)?;
            if before.agents != cfg.agents {
                write_stand_ins(repo, &before, cfg, policy, &mut created)?;
            }
            Ok(out)
        },
        || remove_created(created.take()),
    )
}

fn remove_created(created: Vec<PathBuf>) {
    for path in created.into_iter().rev() {
        if path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            let _ = std::fs::remove_dir(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn write_stand_ins(
    repo: &Path,
    before: &RepoConfigFile,
    after: &RepoConfigFile,
    policy: RosterTransitionPolicy,
    created: &mut Vec<std::path::PathBuf>,
) -> anyhow::Result<()> {
    // No active plan means there is no plan gate to preserve and no reason to
    // pay for a fold. This also keeps pre-adoption roster setup independent of
    // git history.
    let plans_dir = repo.join(".clank/plans");
    let (stand_ins, all_shas) =
        if plans_dir.is_dir() && policy == RosterTransitionPolicy::PreserveGate {
            let state = crate::rebuild::rebuild_repo_sync_with_policy(
                repo,
                crate::rebuild::CachePolicy::Bypass,
            )?;
            let mut target = latest_gate_target(repo, &state);
            let before_tiers = crate::agent_store::ReviewerTiers::from_roster(&before.agents);
            let after_tiers = crate::agent_store::ReviewerTiers::from_roster(&after.agents);
            (
                plan_roster_stand_ins(before_tiers, after_tiers, policy, target.as_mut())?,
                all_reviewable_shas(&state),
            )
        } else {
            (Vec::new(), Vec::new())
        };

    // Noclobber protects a concurrent or historical human review.
    for stand_in in &stand_ins {
        if let Some(path) = write_stand_in_noclobber(repo, stand_in, &all_shas)? {
            // Say it out loud. A synthetic verdict nobody is told
            // about is one nobody knows to question, and the whole
            // point of `rereview` is that it can be questioned.
            eprintln!(
                "auto-continued {} for `{}` (roster change, not a review) — \
                 `clank rereview` opens a real round",
                &stand_in.sha.as_str()[..7.min(stand_in.sha.as_str().len())],
                stand_in.author.as_str()
            );
            created.push(path);
        }
    }
    Ok(())
}

/// Declare an agent DESCRIPTION in the user-scope `agents`
/// library (role-free). Errors if the label already exists there.
pub fn declare_global_agent(
    home: &Path,
    label: &AgentLabel,
    desc: AgentDescription,
) -> anyhow::Result<()> {
    launchable(desc.tool, desc.launch.as_ref())?;
    crate::cli::team::mutate_user_config(home, |file| {
        if file.agents.contains_key(label) {
            anyhow::bail!(
                "agent `{}` already declared in user-scope `agents`",
                label.as_str()
            );
        }
        file.agents.insert(label.clone(), desc);
        Ok(())
    })?;
    eprintln!("declared `{}` in user-scope `agents`", label.as_str());
    Ok(())
}

/// The role an added agent takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewRole {
    Given(RosterRole),
    /// Master on a roster that has none, otherwise `commit`.
    Default,
}

impl From<RosterRole> for NewRole {
    fn from(role: RosterRole) -> Self {
        NewRole::Given(role)
    }
}

impl NewRole {
    fn on(self, roster: &RepoConfigFile) -> RosterRole {
        match self {
            NewRole::Given(role) => role,
            NewRole::Default
                if roster
                    .agents
                    .values()
                    .any(|agent| agent.role == RosterRole::Master) =>
            {
                RosterRole::Commit
            }
            NewRole::Default => RosterRole::Master,
        }
    }

    /// Why a defaulted agent became master, so it never happens silently.
    fn why(self, role: RosterRole) -> &'static str {
        match (self, role) {
            (NewRole::Default, RosterRole::Master) => " (the roster had no master)",
            _ => "",
        }
    }
}

/// Serializes an add's read, role decision and write, so two adds to a
/// roster with no master cannot both make theirs master, and neither
/// write loses the other's agent. Process state, so it lives in the
/// runtime namespace rather than the working tree.
fn roster_lock(repo: &Path) -> anyhow::Result<std::fs::File> {
    Ok(super::plan_mutation::runtime_lock(repo, "roster")?.0)
}

/// Insert a fresh agent (built inline from a description) into
/// THIS repo's roster with the given role. Errors if the label is
/// already on the roster (a roster entry is never silently
/// overwritten).
pub fn add_repo_roster_agent(
    repo: &Path,
    label: &AgentLabel,
    desc: AgentDescription,
    role: impl Into<NewRole>,
) -> anyhow::Result<()> {
    insert_roster_agent(
        repo,
        label,
        role.into(),
        || Ok(desc),
        crate::cli::init::support_before_first_config,
        "",
    )?;
    Ok(())
}

fn insert_roster_agent(
    repo: &Path,
    label: &AgentLabel,
    choice: NewRole,
    describe: impl FnOnce() -> anyhow::Result<AgentDescription>,
    setup: impl FnOnce(&Path) -> anyhow::Result<Option<crate::cli::init::SupportSetup>>,
    origin: &str,
) -> anyhow::Result<Option<crate::cli::init::SupportSetup>> {
    insert_roster_entry(
        repo,
        label,
        choice,
        |_| describe(),
        |repo, _| setup(repo),
        publish_entry,
        origin,
    )
}

/// What an add is preparing, for the step that runs before it is
/// published.
struct Pending<'a> {
    /// The roster as it stands, without the new entry.
    roster: &'a RepoConfigFile,
    desc: &'a AgentDescription,
    role: RosterRole,
    /// Each file or directory the step creates, recorded before it is
    /// written, so a failure removes exactly those.
    created: &'a mut Vec<PathBuf>,
}

/// The one add path. `setup` runs after the add is validated and before
/// `publish` puts the entry on the roster, all in the one config
/// transaction every roster writer shares, so
/// a failed setup publishes nothing, what it created is removed, and a
/// concurrent first add sees this one's roster.
fn insert_roster_entry<S>(
    repo: &Path,
    label: &AgentLabel,
    choice: NewRole,
    describe: impl FnOnce(&RepoConfigFile) -> anyhow::Result<AgentDescription>,
    setup: impl FnOnce(&Path, Pending<'_>) -> anyhow::Result<S>,
    publish: impl FnOnce(&mut RepoConfigFile, &AgentLabel, RosterAgent) -> anyhow::Result<()>,
    origin: &str,
) -> anyhow::Result<S> {
    let _roster = roster_lock(repo)?;
    let (role, setup) = edit_roster_creating(
        repo,
        RosterTransitionPolicy::PreserveGate,
        |repo_cfg, created| {
            let role = choice.on(repo_cfg);
            if repo_cfg.agents.contains_key(label) {
                anyhow::bail!(
                    "agent `{label}` is already on this repo's roster. \
                     Remove it with `clank agent remove {label}` first, or pick a different name.",
                    label = label.as_str()
                );
            }
            let desc = describe(repo_cfg)?;
            launchable(desc.tool, desc.launch.as_ref())?;
            let setup = setup(
                repo,
                Pending {
                    roster: repo_cfg,
                    desc: &desc,
                    role,
                    created,
                },
            )?;
            publish(repo_cfg, label, RosterAgent::from_description(desc, role))?;
            Ok((role, setup))
        },
    )?;
    eprintln!(
        "added `{}` to this repo's roster: {}{}{origin}",
        label.as_str(),
        role_phrase(role),
        choice.why(role)
    );
    Ok(setup)
}

fn publish_entry(
    roster: &mut RepoConfigFile,
    label: &AgentLabel,
    entry: RosterAgent,
) -> anyhow::Result<()> {
    roster.agents.insert(label.clone(), entry);
    Ok(())
}

/// Add `<label>` to THIS repo's roster BY NAME: copy its
/// description from the user-scope `agents` library and insert it
/// with the given role. Errors if the label isn't in the library
/// (suggesting `--tool` to define it inline, or `team agent add
/// --tool` to populate the library first).
/// The description `<label>` carries in the user-scope `agents`
/// library. Errors with the two ways to define one when absent.
fn library_description(
    home: Option<&Path>,
    label: &AgentLabel,
) -> anyhow::Result<AgentDescription> {
    home.map(|h| -> anyhow::Result<Option<AgentDescription>> {
        Ok(read_user_config(h)?.agents.get(label).cloned())
    })
    .transpose()?
    .flatten()
    .ok_or_else(|| {
        anyhow::anyhow!(
            "unknown agent `{label}`: not in the user-scope `agents` library. \
             Define it inline with `clank agent add {label} --tool <claude|codex|grok|opencode|agy>`, \
             or add it to the library first with \
             `clank team agent add {label} --tool <claude|codex|grok|opencode|agy>`.",
            label = label.as_str()
        )
    })
}

pub fn add_repo_roster_agent_by_name(
    repo: &Path,
    home: Option<&Path>,
    label: &AgentLabel,
    role: impl Into<NewRole>,
) -> anyhow::Result<()> {
    add_by_name(repo, home, label, role.into(), (None, None))
}

/// [`add_repo_roster_agent_by_name`], with `pin`'s model and effort set
/// over the library's own where given.
fn add_by_name(
    repo: &Path,
    home: Option<&Path>,
    label: &AgentLabel,
    role: NewRole,
    pin: (Option<String>, Option<String>),
) -> anyhow::Result<()> {
    insert_roster_agent(
        repo,
        label,
        role,
        || pinned_library_description(home, label, pin),
        crate::cli::init::support_before_first_config,
        " (copied from the library)",
    )?;
    Ok(())
}

/// `label`'s description in the user-scope library, with `pin`'s model
/// and effort set over the library's own where given.
pub(crate) fn pinned_library_description(
    home: Option<&Path>,
    label: &AgentLabel,
    pin: (Option<String>, Option<String>),
) -> anyhow::Result<AgentDescription> {
    let mut desc = library_description(home, label)?;
    if let (None, None) = pin {
        return Ok(desc);
    }
    let launch = desc.launch.get_or_insert_default();
    launch.model = pin.0.or(launch.model.take());
    launch.effort = pin.1.or(launch.effort.take());
    Ok(desc)
}

/// Make `label`, described by `desc`, the one agent and master of
/// `repo`'s roster, whose clank support the caller has already set up.
/// Refused on a roster that has any agent.
pub(crate) fn add_first_master(
    repo: &Path,
    label: &AgentLabel,
    desc: AgentDescription,
) -> anyhow::Result<()> {
    insert_roster_entry(
        repo,
        label,
        NewRole::Given(RosterRole::Master),
        |roster| {
            anyhow::ensure!(
                roster.agents.is_empty(),
                "{} already has a roster ({})",
                repo.display(),
                roster
                    .agents
                    .keys()
                    .map(AgentLabel::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            Ok(desc)
        },
        |_, _| Ok(()),
        publish_entry,
        "",
    )
}

/// Add `name` to THIS repo's roster as a copy of `from`: the same tool,
/// launch and initial prompt, the role `tier` (standby when `None`, so a
/// clone never silently joins the gate), and `from`'s auto-mode
/// override. `name` starts in a fork of `from`'s bound session, told it
/// is `name` and not `from`; it starts fresh with `fresh`, or when that
/// session cannot be forked. Refuses a `from` not on the roster, a
/// `name` already on it, and a `name` whose directory still holds a
/// binding, fork spec or config. Starts nothing itself: the roster
/// entry, published only once the launch seed is on disk, is what
/// launches it.
pub fn clone_repo_agent(
    repo: &Path,
    home: Option<&Path>,
    from: &AgentLabel,
    name: &AgentLabel,
    tier: Option<ReviewKind>,
    fresh: bool,
) -> anyhow::Result<()> {
    clone_repo_agent_via(
        repo,
        crate::agent_env::StoreCaller::Home(home),
        from,
        name,
        tier,
        fresh,
        publish_entry,
    )
}

/// [`clone_repo_agent`] for `caller`, whose environment `from`'s launch
/// profile inherits when its session is looked for.
pub(crate) fn clone_repo_agent_as(
    repo: &Path,
    caller: crate::agent_env::StoreCaller<'_>,
    from: &AgentLabel,
    name: &AgentLabel,
    tier: Option<ReviewKind>,
    fresh: bool,
) -> anyhow::Result<()> {
    clone_repo_agent_via(repo, caller, from, name, tier, fresh, publish_entry)
}

fn clone_repo_agent_via(
    repo: &Path,
    caller: crate::agent_env::StoreCaller<'_>,
    from: &AgentLabel,
    name: &AgentLabel,
    tier: Option<ReviewKind>,
    fresh: bool,
    publish: impl FnOnce(&mut RepoConfigFile, &AgentLabel, RosterAgent) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let role = tier.map_or(RosterRole::Standby, RosterRole::from);
    let seed = insert_roster_entry(
        repo,
        name,
        NewRole::Given(role),
        |roster| {
            roster
                .agents
                .get(from)
                .map(RosterAgent::to_description)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "agent `{}` is not on this repo's roster, so there is nothing to clone",
                        from.as_str()
                    )
                })
        },
        |repo, pending| prepare_clone(repo, &caller, from, name, fresh, pending),
        publish,
        &format!(" (cloned from `{}`)", from.as_str()),
    )?;
    let report = crate::cli::fork::summarize_seeds(&[(from.as_str().to_string(), seed)], repo);
    for line in &report.warnings {
        eprintln!("{line}");
    }
    eprintln!(
        "`{}` starts in {}",
        name.as_str(),
        if report.to_fork > 0 {
            format!("a fork of `{}`'s session", from.as_str())
        } else {
            "a fresh session".to_string()
        }
    );
    if let Some(note) = pane_note(super::open_zellij::in_session(), name) {
        eprintln!("{note}");
    }
    Ok(())
}

/// Write `name`'s launch seed: `from`'s per-agent settings and the fork
/// spec its first start consumes. Refuses a directory that still holds
/// launch state rather than clearing it, since a removed agent's
/// directory is kept on purpose; history alone (feedback, events) is
/// neither refused nor touched.
fn prepare_clone(
    repo: &Path,
    caller: &crate::agent_env::StoreCaller<'_>,
    from: &AgentLabel,
    name: &AgentLabel,
    fresh: bool,
    pending: Pending<'_>,
) -> anyhow::Result<crate::cli::fork::SeedSource> {
    use crate::cli::fork::{ForkSpec, GrokForkIntent, classify_binding, fork_spec_path};
    let dir = crate::agent_store::agents_root(repo).join(name.as_str());
    let spec_path = fork_spec_path(repo, name);
    let held = if crate::agent_store::binding(repo, name)?.is_some() {
        Some("a session binding")
    } else if spec_path.symlink_metadata().is_ok() {
        Some("a pending fork spec")
    } else if load_agent_config(repo, name)?.is_some() {
        Some("an agent config")
    } else {
        None
    };
    if let Some(what) = held {
        anyhow::bail!(
            "`{}` still holds {what}, left by a removed agent named `{}`; \
             pick another name for the clone",
            dir.display(),
            name.as_str()
        );
    }
    if dir.symlink_metadata().is_err() {
        pending.created.push(dir);
    }

    // The clone launches the tool its roster entry is configured for, and
    // a start retires a spec for any other, so a binding left from before
    // `from` changed tools is superseded rather than forked.
    let tool = pending.desc.tool;
    let bound = match crate::agent_store::binding(repo, from)? {
        Some(session) if session.tool == tool => Some(session.id.as_str().to_string()),
        Some(session) => {
            eprintln!(
                "warning: `{}` is configured for {} but bound to a {} session, which `{}` \
                 cannot fork; it starts fresh",
                from.as_str(),
                tool.as_str(),
                session.tool.as_str(),
                name.as_str()
            );
            None
        }
        None => None,
    };
    let store = crate::session_probe::store_root(&tool, pending.desc.launch.as_ref(), repo, caller);
    let (from_session, seed) = classify_binding(tool, bound, store.as_deref(), fresh);
    let from_master = pending
        .roster
        .agents
        .get(from)
        .is_some_and(|a| a.role == RosterRole::Master);
    let mut spec = ForkSpec {
        tool,
        from_session,
        prompt: String::new(),
        grok: if tool == Tool::Grok {
            Some(GrokForkIntent::new(repo)?)
        } else {
            None
        },
        fork_request: None,
    };
    spec.prompt = clone_prompt(
        repo,
        from,
        name,
        pending.role,
        from_master,
        spec.from_session.is_some(),
        !spec.prepares_child(),
    );
    pending.created.push(spec_path);
    crate::cli::fork::save_fork_spec(repo, name, &spec)?;

    // Carbon-copied like `fork create` does: the override only, never
    // the binding, and never the wake sources, which watch for `from`.
    if let Some(auto_mode) = load_agent_config(repo, from)?.and_then(|c| c.auto_mode) {
        let created = crate::agent_store::create_agent_config(repo, name, |cfg| {
            cfg.auto_mode = Some(auto_mode)
        })?;
        pending.created.push(created);
    }
    Ok(seed)
}

/// The forked session carries `from`'s whole conversation, including
/// who it was, so the orientation has to override that identity.
fn clone_prompt(
    repo: &Path,
    from: &AgentLabel,
    name: &AgentLabel,
    role: RosterRole,
    from_master: bool,
    forked: bool,
    needs_bind: bool,
) -> String {
    let mut prompt = format!(
        "You are now `{name}`, {role} in {repo}, cloned from `{from}`{session}. \
         You are not `{from}`.",
        name = name.as_str(),
        role = role_phrase(role),
        repo = repo.display(),
        from = from.as_str(),
        session = if forked { "'s session" } else { "" },
    );
    if forked {
        prompt.push_str(&format!(
            " A request left unanswered at the end of your history was `{}`'s, not yours.",
            from.as_str()
        ));
    }
    if from_master {
        prompt.push_str(
            " You are not the master either: do not run master commands \
             (promoting, implementing or finishing plans, or changing the roster).",
        );
    }
    if needs_bind {
        prompt.push_str(&format!(
            " Run `clank as {}` to bind this session.",
            name.as_str()
        ));
    }
    prompt
}

/// Replace `<out>` on THIS repo's roster with `<in>`, carrying the
/// outgoing agent's role across unchanged.
///
/// ONE config write: the role is never observed vacant, so no pass can
/// see a gate whose expected reviewer set has silently shrunk.
///
/// Pure config, like every sibling roster command — the status TUI
/// owns roster→pane convergence (tui-zellij-pane-reconcile). Giving
/// this command its own pane orchestration would make it a second
/// owner, and a pane it created before the write would be
/// roster-absent, which is exactly what the reconciler destroys.
pub fn swap_repo_agent(
    repo: &Path,
    home: Option<&Path>,
    out: &AgentLabel,
    into: &AgentLabel,
) -> anyhow::Result<()> {
    let role = edit_roster(
        repo,
        RosterTransitionPolicy::RequireFreshReview,
        |repo_cfg| {
            let role = match repo_cfg.agents.get(out) {
                Some(a) => a.role,
                None => anyhow::bail!(
                    "agent `{}` is not on this repo's roster, so there is nothing to swap out",
                    out.as_str()
                ),
            };
            // A map keyed by label: inserting onto an existing one COLLAPSES
            // two entries into one. `out` would go, `into`'s tier would be
            // overwritten with `out`'s, and the roster would shrink by one
            // silently — the shrinking expected-reviewer set this command
            // exists to avoid.
            if repo_cfg.agents.contains_key(into) {
                anyhow::bail!(
                    "agent `{into}` is already on this repo's roster, so swapping onto it \
             would drop an entry rather than replace one. To change a tier use \
             `clank agent set-review {into} <tier>`; to drop an agent use \
             `clank agent remove {out}`.",
                    into = into.as_str(),
                    out = out.as_str()
                );
            }
            let desc = library_description(home, into)?;
            repo_cfg.agents.remove(out);
            repo_cfg
                .agents
                .insert(into.clone(), RosterAgent::from_description(desc, role));
            Ok(role)
        },
    )?;
    eprintln!(
        "swapped `{}` out for `{}` as `{}`",
        out.as_str(),
        into.as_str(),
        role_word(role)
    );
    Ok(())
}

/// `clank agent swap <out> <in>` — thin shell.
fn swap(args: AgentSwapArgs) -> anyhow::Result<()> {
    let out = AgentLabel::parse(&args.out)
        .map_err(|e| anyhow::anyhow!("invalid agent label `{}`: {e}", args.out))?;
    let into = AgentLabel::parse(&args.into)
        .map_err(|e| anyhow::anyhow!("invalid agent label `{}`: {e}", args.into))?;
    let repo = resolve_repo(args.repo.as_deref())?;
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    swap_repo_agent(&repo, home.as_deref(), &out, &into)
}

/// `clank agent make-master <name>` — thin shell.
fn promote(args: AgentPromoteArgs) -> anyhow::Result<()> {
    let label = AgentLabel::parse(&args.name)
        .map_err(|e| anyhow::anyhow!("invalid agent label `{}`: {e}", args.name))?;
    let repo = resolve_repo(args.repo.as_deref())?;
    set_repo_master(&repo, &label)?;
    // No zellij relocation here: the status TUI observes the master
    // swap in the config and re-layouts (tui-zellij-pane-reconcile).
    Ok(())
}

/// Set THIS repo's master to `<label>`:
/// `repo.agents[<label>].role = Master`, demoting the previous
/// master (if any, and different) to `Commit`. The agent must
/// already be on the roster.
pub fn set_repo_master(repo: &Path, label: &AgentLabel) -> anyhow::Result<()> {
    let changed = edit_roster(repo, RosterTransitionPolicy::PreserveGate, |repo_cfg| {
        if !repo_cfg.agents.contains_key(label) {
            anyhow::bail!(
                "agent `{label}` is not on this repo's roster. \
             Add it first with `clank agent add {label} --tool <claude|codex|grok|opencode|agy>` \
             (or by name: `clank agent add {label}`).",
                label = label.as_str()
            );
        }

        if repo_cfg.agents.get(label).map(|a| a.role) == Some(RosterRole::Master) {
            eprintln!("note: `{}` is already this repo's master", label.as_str());
            return Ok(false);
        }

        for (other, agent) in repo_cfg.agents.iter_mut() {
            if other != label && agent.role == RosterRole::Master {
                agent.role = RosterRole::Commit;
            }
        }
        if let Some(agent) = repo_cfg.agents.get_mut(label) {
            agent.role = RosterRole::Master;
        }
        Ok(true)
    })?;
    if changed {
        eprintln!("set `{}` as this repo's master", label.as_str());
    }
    Ok(())
}

/// `clank agent set-review <name> <commit|gate>` — thin shell.
fn set_review(args: AgentSetReviewArgs) -> anyhow::Result<()> {
    let label = AgentLabel::parse(&args.name)
        .map_err(|e| anyhow::anyhow!("invalid agent label `{}`: {e}", args.name))?;
    let repo = resolve_repo(args.repo.as_deref())?;
    set_repo_review(&repo, &label, ReviewKind::from(args.review))
}

/// Change a reviewer's tier (`Commit` ↔ `Gate`) IN PLACE — a pure config
/// edit, so the agent's bound session and zellij pane are untouched (the
/// pane's name is the label for both tiers — nothing visual changes). Takes [`ReviewKind`] (which has no `Master` variant) so the
/// "this only ever sets a reviewer tier" invariant is compiler-enforced —
/// a caller cannot ask to write a second master. Refuses if `<label>` is
/// the master (changing the master is `clank agent make-master`, which
/// auto-demotes the old one) or isn't on the roster; no-op if already at
/// `tier`.
pub fn set_repo_review(repo: &Path, label: &AgentLabel, tier: ReviewKind) -> anyhow::Result<()> {
    let new_role = RosterRole::from(tier);
    let changed = edit_roster(repo, RosterTransitionPolicy::PreserveGate, |repo_cfg| {
        let agent = match repo_cfg.agents.get_mut(label) {
            Some(a) => a,
            None => anyhow::bail!(
                "agent `{label}` is not on this repo's roster. \
             Add it with `clank agent add {label}` first.",
                label = label.as_str()
            ),
        };
        if agent.role == RosterRole::Master {
            anyhow::bail!(
                "agent `{}` is the master, not a reviewer. To change the master, \
             promote a different agent with `clank agent make-master <other>` \
             (which demotes the current master).",
                label.as_str()
            );
        }
        if agent.role == new_role {
            eprintln!(
                "note: `{}` is already {}",
                label.as_str(),
                role_phrase(new_role)
            );
            return Ok(false);
        }
        agent.role = new_role;
        Ok(true)
    })?;
    if changed {
        eprintln!("`{}` is now {}", label.as_str(), role_phrase(new_role));
    }
    Ok(())
}

/// `clank agent remove <label>` — thin shell.
fn remove(args: AgentRemoveArgs) -> anyhow::Result<()> {
    let label = AgentLabel::parse(&args.label)
        .map_err(|e| anyhow::anyhow!("invalid agent label `{}`: {e}", args.label))?;
    let repo = resolve_repo(args.repo.as_deref())?;
    // Pane closure is the TUI's roster→pane reconciler's
    // (tui-zellij-pane-reconcile).
    remove_repo_agent(&repo, &label)
}

/// Remove an agent DESCRIPTION from the user-scope `agents`
/// library and scrub every team member that REFERENCES it (a
/// [`crate::cli::teams_config::TeamMember::Ref`] resolving to this
/// label) so no dangling reference survives. Inline team members are
/// self-contained and left untouched.
pub fn remove_global_agent(home: &Path, label: &AgentLabel) -> anyhow::Result<()> {
    use crate::cli::teams_config::TeamMember;
    let touched = crate::cli::team::mutate_user_config(home, |file| {
        if file.agents.remove(label).is_none() {
            anyhow::bail!("agent `{}` not in user-scope `agents`", label.as_str());
        }
        let mut touched = Vec::new();
        for (name, team) in file.teams.iter_mut() {
            let before = team.len();
            team.retain(|key, member| match member {
                TeamMember::Ref(r) => r.agent.as_ref().unwrap_or(key) != label,
                TeamMember::Inline(_) => true,
            });
            if team.len() != before {
                touched.push(name.clone());
            }
        }
        Ok(touched)
    })?;
    if touched.is_empty() {
        eprintln!("removed `{}` from user-scope `agents`", label.as_str());
    } else {
        eprintln!(
            "removed `{}` from user-scope `agents` (and from teams: {})",
            label.as_str(),
            touched.join(", ")
        );
    }
    Ok(())
}

/// Remove an agent from THIS repo's roster. Errors if the label
/// isn't on the roster.
pub fn remove_repo_agent(repo: &Path, label: &AgentLabel) -> anyhow::Result<()> {
    remove_repo_agent_with_policy(repo, label, true)
}

/// The TUI's remove action is offered to reviewers only. The web
/// action uses this guard as well, so a crafted request cannot remove
/// the master merely because the button is absent from its page.
pub fn remove_repo_reviewer(repo: &Path, label: &AgentLabel) -> anyhow::Result<()> {
    remove_repo_agent_with_policy(repo, label, false)
}

fn remove_repo_agent_with_policy(
    repo: &Path,
    label: &AgentLabel,
    allow_master: bool,
) -> anyhow::Result<()> {
    edit_roster(repo, RosterTransitionPolicy::PreserveGate, |repo_cfg| {
        if !allow_master
            && repo_cfg
                .agents
                .get(label)
                .is_some_and(|agent| agent.role == RosterRole::Master)
        {
            anyhow::bail!(
                "the master cannot be removed from the team; promote another agent first"
            );
        }
        if repo_cfg.agents.remove(label).is_none() {
            anyhow::bail!("agent `{}` is not on this repo's roster", label.as_str());
        }
        Ok(())
    })?;
    eprintln!("removed `{}` from this repo's roster", label.as_str());
    Ok(())
}

/// Human word for a non-master roster role (used in `add`
/// confirmations).
fn role_word(role: RosterRole) -> &'static str {
    match role {
        RosterRole::Master => "master",
        RosterRole::Commit => "commit",
        RosterRole::Plan => "plan",
        RosterRole::Final => "final",
        RosterRole::Gate => "gate",
        RosterRole::Standby => "standby",
    }
}

/// What a roster role makes an agent, said in a sentence: "a `commit`
/// reviewer", or "on standby" — standby reviews nothing, so it is not
/// a kind of reviewer.
fn role_phrase(role: RosterRole) -> String {
    match role {
        RosterRole::Standby => "on standby".to_string(),
        RosterRole::Master => "the master".to_string(),
        RosterRole::Commit | RosterRole::Plan | RosterRole::Final | RosterRole::Gate => {
            format!("a `{}` reviewer", role_word(role))
        }
    }
}

fn parse_env_overrides(raw: &[String]) -> anyhow::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for s in raw {
        let (k, v) = s
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("--env value `{s}` must be `KEY=VAL`"))?;
        if k.is_empty() {
            anyhow::bail!("--env key cannot be empty: `{s}`");
        }
        out.insert(k.to_string(), v.to_string());
    }
    Ok(out)
}

/// Construct a `LaunchConfig` from CLI args. Returns `None` when
/// no launch-related flag was passed (Phase 6 default: skeleton
/// declaration's `launch` field is absent rather than `Some({})`).
/// The launch profile `agent add` was given, in either spelling; clap
/// refuses the two mixed.
/// `$HOME`, whose `~/.clank/config.json` holds the agent library. Library
/// operations need nothing else: no repo, no discovery.
fn library_home() -> anyhow::Result<std::path::PathBuf> {
    std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("the agent library needs $HOME"))
}

/// `clank team agent add|remove|list`: your library of agent descriptions.
pub(crate) fn run_library(cmd: crate::cli::TeamAgentCmd) -> anyhow::Result<()> {
    use crate::cli::TeamAgentCmd;
    let home = library_home()?;
    match cmd {
        TeamAgentCmd::Add(a) => {
            let (label, desc) = library_entry(&a)?;
            declare_global_agent(&home, &label, desc)
        }
        TeamAgentCmd::Remove(a) => {
            let label = AgentLabel::parse(&a.label)
                .map_err(|e| anyhow::anyhow!("invalid agent label `{}`: {e}", a.label))?;
            remove_global_agent(&home, &label)
        }
        TeamAgentCmd::List(a) => print_library(&home, a.json),
    }
}

/// The library entry `clank team agent add` describes.
fn library_entry(
    args: &crate::cli::TeamAgentAddArgs,
) -> anyhow::Result<(AgentLabel, AgentDescription)> {
    let label = AgentLabel::parse(&args.label)
        .map_err(|e| anyhow::anyhow!("invalid agent label `{}`: {e}", args.label))?;
    let launch = build_launch(
        args.cmd.clone(),
        args.tool_args.clone(),
        parse_env_overrides(&args.env)?,
        args.model.clone(),
        args.effort.clone(),
    );
    let tool = args.tool.into();
    launchable(tool, launch.as_ref())?;
    Ok((
        label,
        AgentDescription {
            tool,
            launch,
            initial_prompt: args.initial_prompt.clone(),
        },
    ))
}

/// `clank team agent list`: each description's label, tool and launch.
pub fn print_library(home: &Path, json: bool) -> anyhow::Result<()> {
    let file = read_user_config(home)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&file.agents)?);
        return Ok(());
    }
    if file.agents.is_empty() {
        println!(
            "no agents in your library; add one with `clank team agent add <label> --tool <tool>`"
        );
        return Ok(());
    }
    let width = file
        .agents
        .keys()
        .map(|l| l.as_str().len())
        .max()
        .unwrap_or(0);
    for (label, desc) in &file.agents {
        let tool = desc.tool.as_str();
        let line = desc.launch.as_ref().map(|l| {
            let mut words: Vec<String> = l
                .env
                .iter()
                .map(|(k, v)| shell_quote(&format!("{k}={v}")))
                .collect();
            words.push(
                l.command
                    .as_deref()
                    .map(shell_quote)
                    .unwrap_or_else(|| tool.to_string()),
            );
            words.extend(l.args.iter().map(|a| shell_quote(a)));
            words.extend(pin_words(l));
            words.join(" ")
        });
        match line {
            Some(line) => println!("{:<width$}  {tool}  {line}", label.as_str()),
            None => println!("{:<width$}  {tool}", label.as_str()),
        }
    }
    Ok(())
}

/// A launch's pins as `--model`/`--effort` words, for a listing.
fn pin_words(launch: &LaunchConfig) -> Vec<String> {
    [("--model", &launch.model), ("--effort", &launch.effort)]
        .into_iter()
        .filter_map(|(flag, value)| Some(format!("{flag} {}", shell_quote(value.as_ref()?))))
        .collect()
}

fn launch_from_add(args: &AgentAddArgs) -> anyhow::Result<Option<LaunchConfig>> {
    Ok(build_launch(
        args.cmd.clone(),
        args.tool_args.clone(),
        parse_env_overrides(&args.env)?,
        args.model.clone(),
        args.effort.clone(),
    ))
}

/// Refuse a launch whose pin `tool` cannot be started with: a part the
/// tool takes no setting for, a value it does not list, or one its raw
/// arguments already choose. Every writer of a launch and every start
/// asks, so a refusal comes before anything is written or run.
pub(crate) fn launchable(tool: Tool, launch: Option<&LaunchConfig>) -> anyhow::Result<()> {
    pin_args(tool, launch)
        .map(|_| ())
        .map_err(|refusal| anyhow::anyhow!("{refusal}"))
}

fn pin_args(
    tool: Tool,
    launch: Option<&LaunchConfig>,
) -> Result<Vec<String>, clank_core::harness::models::Refusal> {
    launch.map_or(Ok(Vec::new()), |l| {
        clank_core::harness::of(tool).pin_args(l.pin(), &l.args)
    })
}

/// The pin's arguments, where the launch's composer puts them: after any
/// session subcommand, whose own flags codex's `resume` and `fork` take.
/// [`start_with`] refused an unlaunchable pin before any composer runs.
fn push_pin(tool: Tool, launch: Option<&LaunchConfig>, args: &mut Vec<String>) {
    args.extend(pin_args(tool, launch).unwrap_or_default());
}

/// What `clank agent config` was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LaunchRequest {
    Show,
    Change(LaunchChange),
}

/// A change to an agent's launch. The profile, when given, is the whole
/// of its command, arguments and environment: nothing of the old one is
/// kept. Each pin is its own setting, kept unless set or cleared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct LaunchChange {
    /// Everything goes, pins included: the bare tool.
    clear: bool,
    profile: Option<Profile>,
    /// `Some(None)` clears the pin.
    model: Option<Option<String>>,
    effort: Option<Option<String>>,
}

/// A launch's command, arguments and environment, which are set together.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Profile {
    command: Option<String>,
    args: Vec<String>,
    env: BTreeMap<String, String>,
}

impl LaunchChange {
    fn apply(&self, old: Option<LaunchConfig>) -> Option<LaunchConfig> {
        if self.clear {
            return None;
        }
        let mut new = old.unwrap_or_default();
        if let Some(Profile { command, args, env }) = self.profile.clone() {
            new.command = command;
            new.args = args;
            new.env = env;
        }
        if let Some(model) = &self.model {
            new.model = model.clone();
        }
        if let Some(effort) = &self.effort {
            new.effort = effort.clone();
        }
        (!new.is_empty()).then_some(new)
    }
}

/// `clank agent config <name> [...]`: show the profile and the composed
/// command, or change the profile in place first.
async fn launch(args: AgentConfigArgs) -> anyhow::Result<()> {
    launch_with(args, session_holder::find).await
}

async fn launch_with(args: AgentConfigArgs, find_holder: FindHolder) -> anyhow::Result<()> {
    let label = AgentLabel::parse(&args.name)
        .map_err(|e| anyhow::anyhow!("invalid agent label `{}`: {e}", args.name))?;
    let repo = resolve_repo(args.repo.as_deref())?;
    if let LaunchRequest::Change(change) = launch_request(&args)? {
        set_repo_launch(&repo, &label, &change)?;
        eprintln!(
            "`{}`'s launch is changed; it applies from its next start",
            label.as_str()
        );
    }
    let cfg = crate::agent_store::repo_config::read(&repo)?.unwrap_or_default();
    let agent = cfg.agents.get(&label).ok_or_else(|| {
        anyhow::anyhow!("agent `{}` is not on this repo's roster", label.as_str())
    })?;
    println!("{}", describe_launch(agent.tool, agent.launch.as_ref()));
    println!("`clank agent start {}` runs:", label.as_str());
    start_with(
        AgentStartArgs {
            name: args.name,
            repo: Some(repo),
            print: true,
        },
        Purpose::Preview,
        find_holder,
        &super::opencode_fork::Cli,
        &super::agy_fork::Cli::default(),
        exec_composed,
    )
    .await
    .map(|_| ())
}

/// The change `agent config` was asked for, or `None` to only show.
/// What was written is the whole launch: nothing is kept from before.
fn launch_request(args: &AgentConfigArgs) -> anyhow::Result<LaunchRequest> {
    let pin = |value: &Option<String>, clear: bool| match (value, clear) {
        (Some(v), _) => Some(Some(v.clone())),
        (None, true) => Some(None),
        (None, false) => None,
    };
    let change = LaunchChange {
        clear: args.clear,
        profile: (args.cmd.is_some() || !args.env.is_empty() || !args.tool_args.is_empty())
            .then(|| -> anyhow::Result<_> {
                Ok(Profile {
                    command: args.cmd.clone(),
                    args: args.tool_args.clone(),
                    env: parse_env_overrides(&args.env)?,
                })
            })
            .transpose()?,
        model: pin(&args.model, args.clear_model),
        effort: pin(&args.effort, args.clear_effort),
    };
    Ok(if change == LaunchChange::default() {
        LaunchRequest::Show
    } else {
        LaunchRequest::Change(change)
    })
}

/// A launch profile as `agent config` shows it.
fn describe_launch(tool: Tool, launch: Option<&LaunchConfig>) -> String {
    let Some(launch) = launch else {
        return format!("launch: the bare `{}`", tool.as_str());
    };
    let mut out = format!(
        "cmd:  {}",
        launch
            .command
            .as_deref()
            .map(shell_quote)
            .unwrap_or_else(|| format!("{} (the tool's own)", tool.as_str()))
    );
    out.push_str("\nargs:");
    for arg in &launch.args {
        out.push(' ');
        out.push_str(&shell_quote(arg));
    }
    for (key, value) in &launch.env {
        out.push_str(&format!("\nenv:  {key}={}", shell_quote(value)));
    }
    for (what, value) in [("model", &launch.model), ("effort", &launch.effort)] {
        if let Some(value) = value {
            out.push_str(&format!("\n{what}: {value} (pinned)"));
        }
    }
    out
}

/// Change a roster agent's launch in place: one config write, leaving its
/// role, session binding and every other agent as they are, and none at
/// all when the result is not [`launchable`].
fn set_repo_launch(repo: &Path, label: &AgentLabel, change: &LaunchChange) -> anyhow::Result<()> {
    edit_roster(repo, RosterTransitionPolicy::PreserveGate, |repo_cfg| {
        let Some(agent) = repo_cfg.agents.get_mut(label) else {
            anyhow::bail!(
                "agent `{label}` is not on this repo's roster. \
                 Add it with `clank agent add {label}` first.",
                label = label.as_str()
            );
        };
        let launch = change.apply(agent.launch.clone());
        launchable(agent.tool, launch.as_ref())?;
        agent.launch = launch;
        Ok(())
    })
}

pub(crate) fn build_launch(
    command: Option<String>,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    model: Option<String>,
    effort: Option<String>,
) -> Option<LaunchConfig> {
    let launch = LaunchConfig {
        command,
        args,
        env,
        model,
        effort,
    };
    (!launch.is_empty()).then_some(launch)
}

#[cfg(test)]
mod tests {
    fn lbl(s: &str) -> AgentLabel {
        AgentLabel::parse(s).unwrap()
    }

    #[test]
    fn an_add_in_zellij_says_the_tui_opens_the_pane() {
        let painter = lbl("painter");
        let note = pane_note(true, &painter).unwrap();
        assert!(note.contains("opens `painter`'s pane on its own"), "{note}");
        assert!(
            note.contains("do not run `clank agent start painter`"),
            "{note}"
        );
        assert_eq!(pane_note(false, &painter), None);
    }

    /// Every roster command is a pure config write; the status TUI
    /// owns roster→pane convergence (tui-zellij-pane-reconcile).
    ///
    /// `agent swap` rests on this entirely. A roster command that
    /// created a pane would be a SECOND owner of pane lifecycle, and a
    /// pane created before its config write is roster-absent — which
    /// is exactly what the reconciler destroys, so the command would
    /// race the owner into losing the position it meant to preserve.
    /// Asking whether this is a Zellij session touches no pane, so it
    /// is the one call allowed.
    #[test]
    fn roster_commands_never_touch_zellij() {
        // Split so this assertion is not itself a match.
        let calls = [concat!("open_", "zellij"), concat!("zellij", "_action")];
        let session_check = concat!("open_", "zellij::in_session()");
        for (n, line) in include_str!("agent.rs").lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            let code = code.replace(session_check, "");
            for c in calls {
                assert!(!code.contains(c), "agent.rs:{} calls {c}: {line}", n + 1);
            }
        }
    }

    use super::*;
    use crate::cli::opencode_session::tests::OpenCode;
    use clank_core::ids::SessionId;

    fn label(s: &str) -> AgentLabel {
        AgentLabel::parse(s).unwrap()
    }

    #[test]
    fn opencode_restore_args_use_session_flag() {
        // opencode-agent-tool M0: per `opencode run --help`,
        // -s/--session continues a session (the M1 spike verifies the
        // TUI form; full composition is M2).
        let args = session_restore_args(
            clank_core::Tool::OpenCode,
            "ses_8f2a1b3c4d5e6f70",
            std::path::Path::new("/repo"),
        );
        assert_eq!(args, vec!["--session", "ses_8f2a1b3c4d5e6f70"]);
    }

    fn opencode_session() -> Session {
        Session {
            id: clank_core::ids::SessionId::parse("ses_8f2a1b3c4d5e6f70").unwrap(),
            tool: Tool::OpenCode,
            updated_at: "2026-06-04T12:00:00Z".to_string(),
            transcript: None,
        }
    }

    const BOOTSTRAP_VAR: &str = "CLANK_BOOTSTRAP_SESSION_ID";

    #[test]
    fn an_opencode_resume_launch_carries_the_bootstrap_session_id() {
        // The resume composition knows the exact session, so it hands
        // the plugin its one owned identity for the load-time
        // bootstrap arm (opencode-wake-bootstraps-and-surfaces).
        let s = opencode_session();
        let c = compose_launch(Path::new("/repo"), &label("kimi"), &s, None, None);
        assert_eq!(
            c.env_overrides.get(BOOTSTRAP_VAR).map(String::as_str),
            Some("ses_8f2a1b3c4d5e6f70")
        );
    }

    #[test]
    fn non_opencode_resumes_do_not_carry_the_bootstrap_id() {
        for s in [claude_session(), codex_session(), grok_session()] {
            let c = compose_launch(Path::new("/repo"), &label("tester"), &s, None, None);
            assert!(
                !c.env_overrides.contains_key(BOOTSTRAP_VAR),
                "{:?} must not carry it",
                s.tool
            );
        }
    }

    /// Every way clank starts Claude (resume, fresh, fork) runs it
    /// without agent view; no other tool is given the variable.
    #[test]
    fn every_claude_launch_runs_without_agent_view() {
        let fork = |tool| {
            let spec = crate::cli::fork::ForkSpec {
                fork_request: None,
                grok: None,
                tool,
                from_session: None,
                prompt: "orient".into(),
            };
            compose_fork_launch(
                &label("tester"),
                &spec,
                &desc_with(tool, None),
                Path::new("/repo/.clank/worktrees/x"),
                &crate::agent_env::StoreCaller::Home(None),
            )
        };
        for s in [
            claude_session(),
            codex_session(),
            grok_session(),
            opencode_session(),
        ] {
            let launches = [
                compose_launch(Path::new("/repo"), &label("tester"), &s, None, None),
                compose_bootstrap_launch(
                    Path::new("/repo"),
                    &label("tester"),
                    &desc_with(s.tool, None),
                )
                .unwrap(),
                fork(s.tool),
            ];
            for c in launches {
                assert_eq!(
                    c.env_overrides.get(DISABLE_AGENT_VIEW).map(String::as_str),
                    (s.tool == Tool::Claude).then_some("1"),
                    "{:?}: {:?}",
                    s.tool,
                    c.args
                );
            }
        }
    }

    #[test]
    fn a_profile_can_turn_agent_view_back_on() {
        let launch = LaunchConfig {
            env: [(DISABLE_AGENT_VIEW.to_string(), "0".to_string())].into(),
            ..Default::default()
        };
        let c = compose_bootstrap_launch(
            Path::new("/repo"),
            &label("tester"),
            &desc_with(Tool::Claude, Some(launch)),
        )
        .unwrap();
        assert_eq!(
            c.env_overrides.get(DISABLE_AGENT_VIEW).map(String::as_str),
            Some("0")
        );
    }

    #[test]
    fn fresh_and_sourceless_fork_launches_omit_the_bootstrap_id() {
        // The id is unknowable until opencode mints it, so neither
        // launch can own one — and neither may inherit a parent's.
        let desc = desc_with(Tool::OpenCode, None);
        let fresh = compose_bootstrap_launch(Path::new("/repo"), &label("kimi"), &desc).unwrap();
        assert!(!fresh.env_overrides.contains_key(BOOTSTRAP_VAR));

        let spec = crate::cli::fork::ForkSpec {
            fork_request: None,
            grok: None,
            tool: Tool::OpenCode,
            from_session: None,
            prompt: "orient".into(),
        };
        let fork = compose_fork_launch(
            &label("kimi"),
            &spec,
            &desc,
            Path::new("/repo/.clank/worktrees/x"),
            &crate::agent_env::StoreCaller::Home(None),
        );
        assert!(!fork.env_overrides.contains_key(BOOTSTRAP_VAR));
    }

    #[test]
    fn read_repo_config_fails_closed_on_legacy_shape() {
        // codex a52d486: a legacy `{"team":"dev"}` would deserialize (the
        // `team` key lands in `extra`) and a roster mutation would rewrite
        // a mixed old/new config. the config read must fail closed with
        // the re-init hint instead, so agent add/remove/promote refuse.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".clank")).unwrap();
        std::fs::write(dir.path().join(".clank/config.json"), r#"{"team":"dev"}"#).unwrap();
        let err = crate::agent_store::repo_config::read(dir.path())
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("old team schema") && err.contains("clank init"),
            "expected re-init hint; got: {err}"
        );
    }

    fn make_session() -> Session {
        Session {
            id: clank_core::ids::SessionId::parse("11111111-1111-1111-1111-111111111111").unwrap(),
            tool: Tool::Claude,
            updated_at: "2026-06-04T12:00:00Z".to_string(),
            transcript: None,
        }
    }

    // ── compose_launch initial-prompt tests ────────────────────

    fn claude_session() -> Session {
        Session {
            id: clank_core::ids::SessionId::parse("aaaaaaaa-1111-2222-3333-444444444444").unwrap(),
            tool: Tool::Claude,
            updated_at: "2026-06-04T12:00:00Z".to_string(),
            transcript: None,
        }
    }

    fn codex_session() -> Session {
        Session {
            id: clank_core::ids::SessionId::parse("bbbbbbbb-1111-2222-3333-444444444444").unwrap(),
            tool: Tool::Codex,
            updated_at: "2026-06-04T12:00:00Z".to_string(),
            transcript: None,
        }
    }

    fn grok_session() -> Session {
        Session {
            id: clank_core::ids::SessionId::parse("cccccccc-1111-2222-3333-444444444444").unwrap(),
            tool: Tool::Grok,
            updated_at: "2026-06-04T12:00:00Z".to_string(),
            transcript: None,
        }
    }

    #[test]
    fn an_attach_launch_is_the_subcommand_alone_under_the_profiles_program() {
        // The profile's args (`--agent <profile>`, …) belong to the
        // process already running with them; `attach` is a subcommand
        // and takes only the short id (a-session-has-one-holder).
        let launch = LaunchConfig {
            command: Some("/opt/bin/claude-wrapper".into()),
            args: vec!["--agent".into(), "reviewer".into()],
            env: BTreeMap::from([
                ("CLANK_X".to_string(), "1".to_string()),
                (DISABLE_AGENT_VIEW.to_string(), "1".to_string()),
            ]),
            ..Default::default()
        };
        let c = compose_attach_launch(Tool::Claude, &label("claude"), Some(&launch), "1f47fd71");
        assert_eq!(c.program, "/opt/bin/claude-wrapper");
        assert_eq!(c.args, ["attach", "1f47fd71"]);
        assert_eq!(
            c.env_overrides.get("CLANK_X").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            c.env_overrides.get(DISABLE_AGENT_VIEW).map(String::as_str),
            Some("0")
        );
        let bare = compose_attach_launch(Tool::Claude, &label("claude"), None, "1f47fd71");
        assert_eq!(bare.program, "claude");
        assert_eq!(bare.args, ["attach", "1f47fd71"]);
        assert_eq!(
            bare.env_overrides
                .get(DISABLE_AGENT_VIEW)
                .map(String::as_str),
            Some("0")
        );
    }

    #[test]
    fn grok_launch_resumes_by_id_with_cwd_and_trust() {
        // grok-first-class: restore = --resume <id> --cwd <repo>, and
        // every grok launch carries --trust (folder-trust bypass) IN
        // the composed argv so --print previews it honestly.
        let s = grok_session();
        let c = compose_launch(Path::new("/repo"), &lbl("tester"), &s, None, Some("hello"));
        assert_eq!(c.program, "grok");
        let a: Vec<&str> = c.args.iter().map(|s| s.as_str()).collect();
        assert_eq!(
            a,
            [
                "--resume",
                "cccccccc-1111-2222-3333-444444444444",
                "--cwd",
                "/repo",
                "--trust",
                // grok has no name flag either: derived from the prompt.
                "repo · tester — hello",
            ]
        );
    }

    #[test]
    fn claude_and_codex_launches_never_carry_trust_flag() {
        for s in [claude_session(), codex_session()] {
            let c = compose_launch(Path::new("/repo"), &lbl("tester"), &s, None, None);
            assert!(
                !c.args.iter().any(|a| a == "--trust"),
                "--trust is grok-only, got {:?} for {:?}",
                c.args,
                s.tool
            );
        }
    }

    fn seed_repo_config(repo: &Path, body: &str) {
        std::fs::create_dir_all(repo.join(".clank")).unwrap();
        std::fs::write(repo.join(".clank/config.json"), body).unwrap();
    }

    fn read_repo(repo: &Path) -> crate::cli::teams_config::RepoConfigFile {
        crate::agent_store::repo_config::read(repo)
            .unwrap()
            .unwrap()
    }

    fn desc(tool: Tool) -> AgentDescription {
        AgentDescription {
            tool,
            launch: None,
            initial_prompt: None,
        }
    }

    fn tiers(commit: &[&str], plan: &[&str], final_: &[&str]) -> crate::agent_store::ReviewerTiers {
        crate::agent_store::ReviewerTiers {
            commit: commit.iter().map(|name| label(name)).collect(),
            plan: plan.iter().map(|name| label(name)).collect(),
            final_: final_.iter().map(|name| label(name)).collect(),
        }
    }

    fn gate_target(touched_plan: bool, reviews: &[(&str, clank_core::Verdict)]) -> GateTarget {
        GateTarget {
            sha: clank_core::ids::CommitSha::parse(&"a".repeat(40)).unwrap(),
            touched_plan,
            reviews: reviews
                .iter()
                .map(|(author, verdict)| clank_core::wait::ReviewEntry {
                    author: label(author),
                    verdict: *verdict,
                    at: None,
                })
                .collect(),
        }
    }

    fn target_gate(
        target: &GateTarget,
        tiers: &crate::agent_store::ReviewerTiers,
    ) -> clank_core::vocab::CommitGateState {
        gate_for_target(target, tiers)
    }

    #[test]
    fn reviewer_add_preserves_every_computed_gate_state() {
        use clank_core::Verdict::{Continue, Finished, RequestChanges};
        use clank_core::vocab::CommitGateState;

        struct Case {
            name: &'static str,
            before: crate::agent_store::ReviewerTiers,
            after: crate::agent_store::ReviewerTiers,
            target: GateTarget,
            expected: CommitGateState,
            stand_in: Option<clank_core::Verdict>,
        }
        let cases = [
            Case {
                name: "unreviewed",
                before: tiers(&["alice"], &[], &[]),
                after: tiers(&["alice", "new"], &[], &[]),
                target: gate_target(false, &[]),
                expected: CommitGateState::Unreviewed,
                stand_in: None,
            },
            Case {
                name: "changes requested",
                before: tiers(&["alice"], &[], &[]),
                after: tiers(&["alice", "new"], &[], &[]),
                target: gate_target(false, &[("alice", RequestChanges)]),
                expected: CommitGateState::ChangesRequested,
                stand_in: Some(Continue),
            },
            Case {
                name: "continued",
                before: tiers(&["alice"], &[], &[]),
                after: tiers(&["alice", "new"], &[], &[]),
                target: gate_target(false, &[("alice", Continue)]),
                expected: CommitGateState::Continued,
                stand_in: Some(Continue),
            },
            Case {
                name: "continued pending gate",
                before: tiers(&["alice"], &["gate"], &[]),
                after: tiers(&["alice", "new"], &["gate"], &[]),
                target: gate_target(true, &[("alice", Continue)]),
                expected: CommitGateState::ContinuedPendingGate,
                stand_in: Some(Continue),
            },
            Case {
                name: "finished",
                before: tiers(&["alice"], &[], &["gate"]),
                after: tiers(&["alice"], &["new"], &["gate", "new"]),
                target: gate_target(false, &[("alice", Finished), ("gate", Finished)]),
                expected: CommitGateState::Finished,
                stand_in: Some(Finished),
            },
        ];

        for mut case in cases {
            assert_eq!(
                target_gate(&case.target, &case.before),
                case.expected,
                "{} baseline",
                case.name
            );
            let stand_ins = plan_roster_stand_ins(
                case.before,
                case.after.clone(),
                RosterTransitionPolicy::PreserveGate,
                Some(&mut case.target),
            )
            .unwrap();
            assert_eq!(
                target_gate(&case.target, &case.after),
                case.expected,
                "{} after",
                case.name
            );
            assert_eq!(
                stand_ins.first().map(|s| s.verdict),
                case.stand_in,
                "{} stand-in",
                case.name
            );
            assert_eq!(
                stand_ins.len(),
                usize::from(case.stand_in.is_some()),
                "{} count",
                case.name
            );
        }
    }

    #[test]
    fn promotion_neutralises_the_demoted_masters_new_pending_slot() {
        use clank_core::Verdict::Continue;
        use clank_core::vocab::CommitGateState;

        let before = tiers(&["incoming-master"], &[], &[]);
        let after = tiers(&["old-master"], &[], &[]);
        let mut target = gate_target(false, &[("incoming-master", Continue)]);
        let stand_ins = plan_roster_stand_ins(
            before,
            after.clone(),
            RosterTransitionPolicy::PreserveGate,
            Some(&mut target),
        )
        .unwrap();

        assert_eq!(target_gate(&target, &after), CommitGateState::Continued);
        assert_eq!(stand_ins.len(), 1);
        assert_eq!(stand_ins[0].author, label("old-master"));
        assert_eq!(stand_ins[0].verdict, Continue);
    }

    #[test]
    fn tier_move_uses_the_same_preservation_seam() {
        use clank_core::Verdict::Continue;
        use clank_core::vocab::CommitGateState;

        let before = tiers(&["alice"], &[], &[]);
        let after = tiers(&[], &["alice"], &[]);
        let mut target = gate_target(true, &[]);
        let stand_ins = plan_roster_stand_ins(
            before,
            after.clone(),
            RosterTransitionPolicy::PreserveGate,
            Some(&mut target),
        )
        .unwrap();

        assert_eq!(target_gate(&target, &after), CommitGateState::Continued);
        assert_eq!(stand_ins.len(), 1);
        assert_eq!(stand_ins[0].verdict, Continue);
    }

    #[test]
    fn swap_deliberately_reopens_for_the_replacement() {
        use clank_core::Verdict::Continue;
        use clank_core::vocab::CommitGateState;

        let before = tiers(&["out"], &[], &[]);
        let after = tiers(&["into"], &[], &[]);
        let mut target = gate_target(false, &[("out", Continue)]);
        let stand_ins = plan_roster_stand_ins(
            before,
            after.clone(),
            RosterTransitionPolicy::RequireFreshReview,
            Some(&mut target),
        )
        .unwrap();

        assert!(stand_ins.is_empty());
        assert_eq!(target_gate(&target, &after), CommitGateState::Unreviewed);
    }

    #[test]
    fn existing_real_verdict_is_never_replaced() {
        use clank_core::Verdict::{Continue, RequestChanges};
        use clank_core::vocab::CommitGateState;

        let before = tiers(&["alice"], &[], &[]);
        let after = tiers(&["alice", "returning"], &[], &[]);
        let mut target = gate_target(false, &[("alice", Continue), ("returning", RequestChanges)]);
        let stand_ins = plan_roster_stand_ins(
            before,
            after.clone(),
            RosterTransitionPolicy::PreserveGate,
            Some(&mut target),
        )
        .unwrap();

        assert!(stand_ins.is_empty());
        assert_eq!(
            target_gate(&target, &after),
            CommitGateState::ChangesRequested
        );
        assert_eq!(
            target
                .reviews
                .iter()
                .filter(|review| review.author == label("returning"))
                .count(),
            1
        );
    }

    #[test]
    fn stand_in_write_is_marked_and_never_clobbers_real_feedback() {
        let repo = tempfile::tempdir().unwrap();
        let sha = clank_core::ids::CommitSha::parse(&"b".repeat(40)).unwrap();
        let stand_in = RosterStandIn {
            author: label("new"),
            sha: sha.clone(),
            verdict: clank_core::Verdict::Continue,
        };
        let path = write_stand_in_noclobber(repo.path(), &stand_in, std::slice::from_ref(&sha))
            .unwrap()
            .unwrap();
        let synthetic = std::fs::read_to_string(&path).unwrap();
        assert!(clank_core::feedback_body::is_roster_stand_in(&synthetic));

        std::fs::write(&path, "REQUEST_CHANGES real review\n").unwrap();
        assert!(
            write_stand_in_noclobber(repo.path(), &stand_in, std::slice::from_ref(&sha))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "REQUEST_CHANGES real review\n"
        );
    }

    #[test]
    fn latest_gate_target_never_backfills_older_commits() {
        let repo = tempfile::tempdir().unwrap();
        let old = clank_core::ids::CommitSha::parse(&"1".repeat(40)).unwrap();
        let latest = clank_core::ids::CommitSha::parse(&"2".repeat(40)).unwrap();
        let mut state = crate::repo_state::RepoState::empty(repo.path().to_path_buf());
        state.fold.active_plan = Some(clank_core::repo_state::ActivePlan {
            key: clank_core::ids::PlanKey::parse("example").unwrap(),
            state: clank_core::repo_state::PlanState {
                commits: vec![
                    clank_core::repo_state::PlanTimelineEvent {
                        sha: old,
                        ts: 1,
                        touched_plan: true,
                        touched_code: false,
                    },
                    clank_core::repo_state::PlanTimelineEvent {
                        sha: latest.clone(),
                        ts: 2,
                        touched_plan: false,
                        touched_code: true,
                    },
                ],
            },
        });

        let target = latest_gate_target(repo.path(), &state).unwrap();
        assert_eq!(target.sha, latest);
        assert!(!target.touched_plan);
    }

    #[test]
    fn roster_config_has_one_raw_write_choke_point() {
        let source = include_str!("agent.rs");
        let transaction = concat!("repo_config::", "transact_or_undo(");
        assert_eq!(
            source.matches(transaction).count(),
            1,
            "every roster write must go through edit_roster, which writes the stand-ins"
        );
    }

    // ── agent add, first add in a repo clank never set up ──────

    fn git_repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(["init", "--quiet"])
                .status()
                .unwrap()
                .success()
        );
        repo
    }

    fn hook_path(repo: &Path) -> PathBuf {
        crate::git_io::post_rewrite_slot(repo).unwrap().path()
    }

    /// Every file under `root`, `.git` included, with its bytes.
    fn tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        let mut dirs = vec![root.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    let rel = path.strip_prefix(root).unwrap().to_path_buf();
                    out.insert(rel, std::fs::read(&path).unwrap());
                }
            }
        }
        out
    }

    #[test]
    fn a_first_add_sets_up_what_init_would_and_adds_only_its_agent_as_master() {
        use std::os::unix::fs::PermissionsExt;
        let repo = git_repo();
        let qwen = AgentLabel::parse("qwen").unwrap();
        add_repo_roster_agent(repo.path(), &qwen, desc(Tool::Claude), NewRole::Default).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.path().join(".clank/.gitignore")).unwrap(),
            crate::init_facts::clank_gitignore_body()
        );
        assert!(repo.path().join(".clank/plans").is_dir());
        let hook = hook_path(repo.path());
        assert_eq!(
            std::fs::read_to_string(&hook).unwrap(),
            crate::post_rewrite::POST_REWRITE_BODY
        );
        assert_eq!(
            std::fs::metadata(&hook).unwrap().permissions().mode() & 0o111,
            0o111
        );
        let roster = read_repo(repo.path());
        assert_eq!(roster.agents.keys().collect::<Vec<_>>(), [&qwen]);
        assert_eq!(roster.agents[&qwen].role, RosterRole::Master);
        forget_roster_lock(repo.path());
    }

    #[test]
    fn a_first_add_reports_what_it_installed() {
        let repo = git_repo();
        let setup = insert_roster_agent(
            repo.path(),
            &AgentLabel::parse("qwen").unwrap(),
            NewRole::Default,
            || Ok(desc(Tool::Claude)),
            crate::cli::init::support_before_first_config,
            "",
        )
        .unwrap()
        .expect("a first add sets the repo up");
        assert_eq!(
            setup.summary(),
            "wrote .clank/.gitignore, installed the post-rewrite hook"
        );
        forget_roster_lock(repo.path());
    }

    #[test]
    fn a_first_add_by_name_ignores_the_default_team() {
        let repo = git_repo();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".clank")).unwrap();
        std::fs::write(
            home.path().join(".clank/config.json"),
            r#"{
                "agents": { "boss": { "tool": "claude" }, "qwen": { "tool": "codex" } },
                "teams": { "default": {
                    "boss": { "role": "master" },
                    "qwen": { "role": "commit" }
                } }
            }"#,
        )
        .unwrap();
        let qwen = AgentLabel::parse("qwen").unwrap();
        add_repo_roster_agent_by_name(repo.path(), Some(home.path()), &qwen, NewRole::Default)
            .unwrap();
        let roster = read_repo(repo.path());
        assert_eq!(roster.agents.keys().collect::<Vec<_>>(), [&qwen]);
        assert_eq!(roster.agents[&qwen].role, RosterRole::Master);
        forget_roster_lock(repo.path());
    }

    #[test]
    fn concurrent_first_adds_keep_both_agents_and_one_master() {
        for _ in 0..10 {
            let repo = git_repo();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let adds: Vec<_> = ["claude", "codex"]
                .into_iter()
                .map(|name| {
                    let barrier = barrier.clone();
                    let path = repo.path().to_path_buf();
                    std::thread::spawn(move || {
                        let label = AgentLabel::parse(name).unwrap();
                        barrier.wait();
                        add_repo_roster_agent(&path, &label, desc(Tool::Claude), NewRole::Default)
                            .unwrap();
                    })
                })
                .collect();
            for add in adds {
                add.join().unwrap();
            }
            let roles: Vec<RosterRole> = read_repo(repo.path())
                .agents
                .values()
                .map(|a| a.role)
                .collect();
            assert_eq!(roles.len(), 2, "both adds survive");
            assert_eq!(
                roles.iter().filter(|r| **r == RosterRole::Master).count(),
                1,
                "{roles:?}"
            );
            forget_roster_lock(repo.path());
        }
    }

    #[test]
    fn a_failed_setup_publishes_no_roster() {
        let repo = git_repo();
        let err = insert_roster_agent(
            repo.path(),
            &AgentLabel::parse("qwen").unwrap(),
            NewRole::Default,
            || Ok(desc(Tool::Claude)),
            |_| anyhow::bail!("injected setup failure"),
            "",
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("injected"), "{err:#}");
        assert!(!repo.path().join(".clank/config.json").exists());
        forget_roster_lock(repo.path());
    }

    #[test]
    fn an_unmanaged_clank_gitignore_is_kept_and_fails_the_first_add() {
        let repo = git_repo();
        std::fs::create_dir_all(repo.path().join(".clank")).unwrap();
        let ours = "# mine\n*.log\n";
        std::fs::write(repo.path().join(".clank/.gitignore"), ours).unwrap();
        let qwen = AgentLabel::parse("qwen").unwrap();
        let err = add_repo_roster_agent(repo.path(), &qwen, desc(Tool::Claude), NewRole::Default)
            .unwrap_err();
        assert!(format!("{err:#}").contains("unmanaged content"), "{err:#}");
        assert_eq!(
            std::fs::read_to_string(repo.path().join(".clank/.gitignore")).unwrap(),
            ours
        );
        assert!(!repo.path().join(".clank/config.json").exists());
        forget_roster_lock(repo.path());
    }

    #[test]
    fn a_foreign_hook_is_chained_and_the_first_add_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let repo = git_repo();
        let hook = hook_path(repo.path());
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        let foreign = "#!/bin/sh\necho mine\n";
        std::fs::write(&hook, foreign).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let qwen = AgentLabel::parse("qwen").unwrap();
        let setup = insert_roster_agent(
            repo.path(),
            &qwen,
            NewRole::Default,
            || Ok(desc(Tool::Claude)),
            crate::cli::init::support_before_first_config,
            "",
        )
        .unwrap()
        .expect("a first add sets the repo up");
        assert_eq!(
            std::fs::read_to_string(&hook).unwrap(),
            crate::post_rewrite::WRAPPER_BODY
        );
        assert_eq!(
            std::fs::read_to_string(hook.with_file_name(crate::post_rewrite::CHAINED)).unwrap(),
            foreign
        );
        assert!(
            setup
                .summary()
                .contains("chained your post-rewrite hook behind clank's"),
            "{}",
            setup.summary()
        );
        assert!(read_repo(repo.path()).agents.contains_key(&qwen));
        forget_roster_lock(repo.path());
    }

    #[test]
    fn an_add_to_an_initialized_repo_changes_only_the_roster() {
        let repo = git_repo();
        crate::cli::init::setup_repo_support(repo.path()).unwrap();
        crate::cli::init::seed_bare(None, repo.path()).unwrap();
        let mut before = tree(repo.path());
        let qwen = AgentLabel::parse("qwen").unwrap();
        add_repo_roster_agent(repo.path(), &qwen, desc(Tool::Claude), NewRole::Default).unwrap();
        let mut after = tree(repo.path());
        let config = PathBuf::from(".clank/config.json");
        assert_ne!(before.remove(&config), after.remove(&config));
        assert_eq!(after, before);
        forget_roster_lock(repo.path());
    }

    // ── agent add, default role ──────────────────────────────

    #[test]
    fn a_default_add_to_a_roster_without_a_master_makes_it_master() {
        for body in [
            r#"{ "agents": {} }"#,
            r#"{ "agents": { "codex": { "tool": "codex", "role": "commit" } } }"#,
        ] {
            let repo = tempfile::tempdir().unwrap();
            seed_repo_config(repo.path(), body);
            let claude = AgentLabel::parse("claude").unwrap();
            add_repo_roster_agent(repo.path(), &claude, desc(Tool::Claude), NewRole::Default)
                .unwrap();
            assert_eq!(
                read_repo(repo.path()).agents[&claude].role,
                RosterRole::Master
            );
        }
    }

    #[test]
    fn a_default_add_beside_a_master_is_commit_and_an_explicit_tier_wins() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": { "claude": { "tool": "claude", "role": "master" } } }"#,
        );
        let codex = AgentLabel::parse("codex").unwrap();
        add_repo_roster_agent(repo.path(), &codex, desc(Tool::Codex), NewRole::Default).unwrap();
        assert_eq!(
            read_repo(repo.path()).agents[&codex].role,
            RosterRole::Commit
        );

        let empty = tempfile::tempdir().unwrap();
        seed_repo_config(empty.path(), r#"{ "agents": {} }"#);
        add_repo_roster_agent(empty.path(), &codex, desc(Tool::Codex), RosterRole::Commit).unwrap();
        assert_eq!(
            read_repo(empty.path()).agents[&codex].role,
            RosterRole::Commit
        );
    }

    #[test]
    fn a_default_add_by_name_follows_the_same_rule() {
        let repo = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        seed_repo_config(repo.path(), r#"{ "agents": {} }"#);
        seed_user_config(
            home.path(),
            &[("claude", Tool::Claude), ("codex", Tool::Codex)],
        );
        let claude = AgentLabel::parse("claude").unwrap();
        let codex = AgentLabel::parse("codex").unwrap();
        add_repo_roster_agent_by_name(repo.path(), Some(home.path()), &claude, NewRole::Default)
            .unwrap();
        add_repo_roster_agent_by_name(repo.path(), Some(home.path()), &codex, NewRole::Default)
            .unwrap();
        let roster = read_repo(repo.path());
        assert_eq!(roster.agents[&claude].role, RosterRole::Master);
        assert_eq!(roster.agents[&codex].role, RosterRole::Commit);
    }

    #[test]
    fn concurrent_default_adds_keep_both_agents_and_one_master() {
        for _ in 0..10 {
            let repo = tempfile::tempdir().unwrap();
            seed_repo_config(repo.path(), r#"{ "agents": {} }"#);
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            // One add reaches the repo through a symlink: the lock is keyed
            // by the canonical repo, so an alias is the same lock.
            let alias = tempfile::tempdir().unwrap();
            let linked = alias.path().join("repo");
            std::os::unix::fs::symlink(repo.path(), &linked).unwrap();
            let adds: Vec<_> = [("claude", repo.path().to_path_buf()), ("codex", linked)]
                .into_iter()
                .map(|(name, path)| {
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        let label = AgentLabel::parse(name).unwrap();
                        barrier.wait();
                        add_repo_roster_agent(&path, &label, desc(Tool::Claude), NewRole::Default)
                            .unwrap();
                    })
                })
                .collect();
            for add in adds {
                add.join().unwrap();
            }
            let roles: Vec<RosterRole> = read_repo(repo.path())
                .agents
                .values()
                .map(|a| a.role)
                .collect();
            assert_eq!(roles.len(), 2, "both adds survive");
            assert_eq!(
                roles.iter().filter(|r| **r == RosterRole::Master).count(),
                1,
                "{roles:?}"
            );
            assert!(
                !repo.path().join(".clank/roster.lock").exists(),
                "the lock is process state, not the working tree's"
            );
            forget_roster_lock(repo.path());
        }
    }

    fn forget_roster_lock(repo: &Path) {
        let canonical = dunce::canonicalize(repo).unwrap();
        let _ = std::fs::remove_file(crate::cli::monitor::runtime_path(&canonical, "roster"));
    }

    /// The roster lock excludes a second holder until the first lets go,
    /// whichever spelling of the repo each uses.
    #[test]
    fn the_roster_lock_excludes_across_aliases() {
        let repo = tempfile::tempdir().unwrap();
        let alias = tempfile::tempdir().unwrap();
        let linked = alias.path().join("repo");
        std::os::unix::fs::symlink(repo.path(), &linked).unwrap();
        let held = roster_lock(repo.path()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let _lock = roster_lock(&linked).unwrap();
            tx.send(()).unwrap();
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(300))
                .is_err(),
            "the alias took the lock while it was held"
        );
        drop(held);
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("the alias takes the lock once it is free");
        waiter.join().unwrap();
        forget_roster_lock(repo.path());
    }

    // ── agent add (inline) ───────────────────────────────────

    #[test]
    fn add_repo_roster_agent_inserts_with_role() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": { "claude": { "tool": "claude", "role": "master" } } }"#,
        );
        let codex = AgentLabel::parse("codex").unwrap();
        add_repo_roster_agent(repo.path(), &codex, desc(Tool::Codex), RosterRole::Commit).unwrap();
        let parsed = read_repo(repo.path());
        assert_eq!(parsed.agents[&codex].tool, Tool::Codex);
        assert_eq!(parsed.agents[&codex].role, RosterRole::Commit);
        // master untouched.
        assert_eq!(
            parsed.agents[&AgentLabel::parse("claude").unwrap()].role,
            RosterRole::Master
        );
    }

    #[test]
    fn add_repo_roster_agent_gate_role() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": { "claude": { "tool": "claude", "role": "master" } } }"#,
        );
        let ruthless = AgentLabel::parse("ruthless").unwrap();
        add_repo_roster_agent(repo.path(), &ruthless, desc(Tool::Claude), RosterRole::Gate)
            .unwrap();
        let parsed = read_repo(repo.path());
        assert_eq!(parsed.agents[&ruthless].role, RosterRole::Gate);
    }

    #[test]
    fn add_repo_roster_agent_rejects_duplicate_label() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "codex": { "tool": "codex", "role": "commit" }
            } }"#,
        );
        let codex = AgentLabel::parse("codex").unwrap();
        let err = add_repo_roster_agent(repo.path(), &codex, desc(Tool::Codex), RosterRole::Gate)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("already on this repo's roster"));
        assert!(msg.contains("clank agent remove"));
    }

    // ── agent add (by name, copy-down) ───────────────────────

    fn seed_user_config(home: &Path, agents: &[(&str, Tool)]) {
        let mut cfg = crate::cli::teams_config::UserConfigFile::default();
        for (l, t) in agents {
            cfg.agents.insert(AgentLabel::parse(l).unwrap(), desc(*t));
        }
        std::fs::create_dir_all(home.join(".clank")).unwrap();
        std::fs::write(
            home.join(".clank/config.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn add_by_name_copies_description_from_library() {
        let home = tempfile::tempdir().unwrap();
        seed_user_config(home.path(), &[("ruthless", Tool::Claude)]);
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": { "claude": { "tool": "claude", "role": "master" } } }"#,
        );
        let ruthless = AgentLabel::parse("ruthless").unwrap();
        add_repo_roster_agent_by_name(repo.path(), Some(home.path()), &ruthless, RosterRole::Gate)
            .unwrap();
        let parsed = read_repo(repo.path());
        assert_eq!(parsed.agents[&ruthless].tool, Tool::Claude);
        assert_eq!(parsed.agents[&ruthless].role, RosterRole::Gate);
    }

    #[test]
    fn add_by_name_errors_when_not_in_library() {
        let home = tempfile::tempdir().unwrap();
        seed_user_config(home.path(), &[]);
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": { "claude": { "tool": "claude", "role": "master" } } }"#,
        );
        let phantom = AgentLabel::parse("phantom").unwrap();
        let err = add_repo_roster_agent_by_name(
            repo.path(),
            Some(home.path()),
            &phantom,
            RosterRole::Commit,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("unknown agent `phantom`"));
        assert!(msg.contains("--tool"));
        assert!(msg.contains("clank team agent add phantom"), "{msg}");
    }

    #[test]
    fn add_by_name_rejects_duplicate_label() {
        let home = tempfile::tempdir().unwrap();
        seed_user_config(home.path(), &[("codex", Tool::Codex)]);
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "codex": { "tool": "codex", "role": "commit" }
            } }"#,
        );
        let codex = AgentLabel::parse("codex").unwrap();
        let err =
            add_repo_roster_agent_by_name(repo.path(), Some(home.path()), &codex, RosterRole::Gate)
                .unwrap_err();
        assert!(format!("{err:#}").contains("already on this repo's roster"));
    }

    // ── agent make-master ─────────────────────────────────

    #[test]
    fn set_repo_master_sets_and_demotes_previous() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "codex": { "tool": "codex", "role": "commit" }
            } }"#,
        );
        let codex = AgentLabel::parse("codex").unwrap();
        set_repo_master(repo.path(), &codex).unwrap();
        let parsed = read_repo(repo.path());
        assert_eq!(parsed.agents[&codex].role, RosterRole::Master);
        // Previous master demoted to commit.
        assert_eq!(
            parsed.agents[&AgentLabel::parse("claude").unwrap()].role,
            RosterRole::Commit
        );
    }

    #[test]
    fn set_repo_master_errors_when_not_on_roster() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": { "claude": { "tool": "claude", "role": "master" } } }"#,
        );
        let phantom = AgentLabel::parse("phantom").unwrap();
        let err = set_repo_master(repo.path(), &phantom).unwrap_err();
        assert!(format!("{err:#}").contains("not on this repo's roster"));
    }

    #[test]
    fn set_repo_master_no_op_when_already_master() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": { "claude": { "tool": "claude", "role": "master" } } }"#,
        );
        let claude = AgentLabel::parse("claude").unwrap();
        set_repo_master(repo.path(), &claude).unwrap();
        let parsed = read_repo(repo.path());
        assert_eq!(parsed.agents[&claude].role, RosterRole::Master);
    }

    // ── agent config, and add's `--` ────────────────────────

    fn parse(argv: &[&str]) -> Result<crate::cli::AgentCmd, clap::Error> {
        use clap::Parser as _;
        let cli = crate::cli::command::Cli::try_parse_from(argv.iter().copied())?;
        match cli.command {
            crate::cli::command::Command::Agent(a) => Ok(a.command),
            _ => panic!("not an agent command"),
        }
    }

    fn add_args(argv: &[&str]) -> AgentAddArgs {
        let mut full = vec!["clank", "agent", "add"];
        full.extend_from_slice(argv);
        match parse(&full).unwrap() {
            crate::cli::AgentCmd::Add(a) => a,
            other => panic!("{other:?}"),
        }
    }

    fn launch_args(argv: &[&str]) -> AgentConfigArgs {
        let mut full = vec!["clank", "agent", "config"];
        full.extend_from_slice(argv);
        match parse(&full).unwrap() {
            crate::cli::AgentCmd::Config(a) => a,
            other => panic!("{other:?}"),
        }
    }

    const AWKWARD: [&str; 6] = [
        "--no-daemon",
        "-c",
        r#"k=["a","b c"]"#,
        "",
        "--review",
        "it's \"quoted\"",
    ];

    #[test]
    fn everything_after_the_double_dash_is_the_tools_arguments_verbatim() {
        let mut argv = vec!["web", "--tool", "codex", "--env", "CODEX_HOME=/h", "--"];
        argv.extend(AWKWARD);
        let launch = launch_from_add(&add_args(&argv)).unwrap().unwrap();
        assert_eq!(launch.args, AWKWARD);
        assert_eq!(launch.env.get("CODEX_HOME").map(String::as_str), Some("/h"));
        assert_eq!(launch.command, None);
    }

    #[test]
    fn agent_add_stores_the_arguments_after_the_double_dash_on_the_roster() {
        let repo = tempfile::tempdir().unwrap();
        crate::git_plumbing::init_repo(repo.path()).unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": { "claude": { "tool": "claude", "role": "master" } } }"#,
        );
        let path = repo.path().to_str().unwrap().to_string();
        let mut argv = vec![
            "web", "--tool", "codex", "--review", "standby", "--repo", &path, "--",
        ];
        argv.extend(AWKWARD);
        add(add_args(&argv)).unwrap();
        let roster = read_repo(repo.path());
        let web = &roster.agents[&AgentLabel::parse("web").unwrap()];
        assert_eq!(web.launch.as_ref().unwrap().args, AWKWARD);
        assert_eq!(web.role, RosterRole::Standby);
    }

    #[test]
    fn launch_without_a_change_only_shows_and_refuses_contradictions() {
        assert_eq!(
            launch_request(&launch_args(&["web"])).unwrap(),
            LaunchRequest::Show
        );
        assert_eq!(
            launch_request(&launch_args(&["web", "--"])).unwrap(),
            LaunchRequest::Show
        );
        let mut argv = vec!["web", "--"];
        argv.extend(AWKWARD);
        assert_eq!(launch_args(&argv).tool_args, AWKWARD);
        for bad in [
            &["clank", "agent", "config", "web", "--clear", "--", "x"][..],
            &["clank", "agent", "config", "web", "--clear", "--env", "A=1"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    fn seeded() -> (tempfile::TempDir, AgentLabel) {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "web": { "tool": "codex", "role": "standby", "initial_prompt": "go",
                         "launch": { "args": ["--old"], "env": { "A": "1" } } }
            } }"#,
        );
        (repo, AgentLabel::parse("web").unwrap())
    }

    fn set(repo: &Path, label: &AgentLabel, argv: &[&str]) {
        let LaunchRequest::Change(change) = launch_request(&launch_args(argv)).unwrap() else {
            panic!("{argv:?} only shows");
        };
        set_repo_launch(repo, label, &change).unwrap();
    }

    #[test]
    fn launch_sets_the_whole_profile_in_place_and_nothing_else() {
        let (repo, web) = seeded();
        let before = read_repo(repo.path());
        let mut argv = vec!["web", "--env", "B=2", "--"];
        argv.extend(AWKWARD);
        set(repo.path(), &web, &argv);
        let mut after = read_repo(repo.path());
        let launch = after.agents.get_mut(&web).unwrap().launch.take().unwrap();
        assert_eq!(launch.args, AWKWARD);
        assert_eq!(
            launch.env.keys().collect::<Vec<_>>(),
            ["B"],
            "exactly what was written: the old A=1 is gone"
        );
        assert_eq!(launch.command, None);
        let mut expected = before;
        expected.agents.get_mut(&web).unwrap().launch = None;
        assert_eq!(
            serde_json::to_value(&after).unwrap(),
            serde_json::to_value(&expected).unwrap(),
            "role, prompt and the other agents are untouched"
        );
        let agent = &read_repo(repo.path()).agents[&web];
        let desc = AgentDescription {
            tool: agent.tool,
            launch: agent.launch.clone(),
            initial_prompt: agent.initial_prompt.clone(),
        };
        let composed = compose_bootstrap_launch(repo.path(), &web, &desc).unwrap();
        for arg in AWKWARD {
            assert!(
                composed.args.iter().any(|a| a == arg),
                "{arg:?} in {:?}",
                composed.args
            );
        }
    }

    #[test]
    fn a_launch_without_arguments_has_none_and_clear_is_the_bare_tool() {
        let (repo, web) = seeded();
        set(
            repo.path(),
            &web,
            &["web", "--cmd", "codex2", "--env", "B=2"],
        );
        let launch = read_repo(repo.path()).agents[&web].launch.clone().unwrap();
        assert!(launch.args.is_empty(), "the old --old is gone");
        assert_eq!(launch.command.as_deref(), Some("codex2"));
        assert_eq!(launch.env.keys().collect::<Vec<_>>(), ["B"]);
        set(repo.path(), &web, &["web", "--clear"]);
        assert_eq!(read_repo(repo.path()).agents[&web].launch, None);
    }

    fn running_in_a_pane(_: Option<&Session>, _: &AgentLabel, _: &Path, _: ClaudeQuery) -> Holder {
        Holder::Pane {
            session: "elsewhere".into(),
            tab: "work".into(),
        }
    }

    /// A git repo whose `web` agent is bound to a session a pane runs.
    fn bound_and_running() -> (tempfile::TempDir, String) {
        let (repo, _) = seeded();
        crate::git_plumbing::init_repo(repo.path()).unwrap();
        let state = repo.path().join(".clank/agents/web/state.json");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::fs::write(
            &state,
            r#"{ "version": 1, "binding": { "id": "019a0000-0000-7000-8000-000000000001",
                             "tool": "codex", "updated_at": "2026-10-20T00:00:00Z" } }"#,
        )
        .unwrap();
        let path = repo.path().to_str().unwrap().to_string();
        (repo, path)
    }

    #[tokio::test]
    async fn a_running_agent_can_be_shown_and_changed_for_its_next_start() {
        let (repo, path) = bound_and_running();
        let skeleton = repo.path().join(".clank/agents/web/state.json");
        let bound = std::fs::read_to_string(&skeleton).unwrap();
        launch_with(launch_args(&["web", "--repo", &path]), running_in_a_pane)
            .await
            .unwrap();
        launch_with(
            launch_args(&["web", "--repo", &path, "--", "--new"]),
            running_in_a_pane,
        )
        .await
        .unwrap();
        let web = &read_repo(repo.path()).agents[&AgentLabel::parse("web").unwrap()];
        assert_eq!(web.launch.as_ref().unwrap().args, ["--new"]);
        assert_eq!(
            std::fs::read_to_string(&skeleton).unwrap(),
            bound,
            "binding untouched"
        );
        let err = start_with(
            AgentStartArgs {
                name: "web".into(),
                repo: Some(repo.path().to_path_buf()),
                print: true,
            },
            Purpose::Start,
            running_in_a_pane,
            &NoApiCalls,
            &NoApiCalls,
            never_launched,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("already running"), "{err:#}");
    }

    fn nobody_runs_it(_: Option<&Session>, _: &AgentLabel, _: &Path, _: ClaudeQuery) -> Holder {
        Holder::Nobody
    }

    thread_local! {
        static ASKED: std::cell::RefCell<Vec<(bool, ClaudeQuery)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Records the query it is handed, and whether a session was bound;
    /// a pane runs any fresh copy, so a fresh start stops here.
    fn records_its_query(
        session: Option<&Session>,
        _: &AgentLabel,
        _: &Path,
        claude: ClaudeQuery,
    ) -> Holder {
        ASKED.with(|asked| asked.borrow_mut().push((session.is_some(), claude)));
        match session {
            None => Holder::Pane {
                session: "work".into(),
                tab: "proj".into(),
            },
            Some(_) => Holder::Nobody,
        }
    }

    fn asked() -> Vec<(bool, ClaudeQuery)> {
        ASKED.with(|asked| std::mem::take(&mut *asked.borrow_mut()))
    }

    /// Who holds an agent's session is asked in the store its launch
    /// profile names, whether the agent is bound or starts fresh: its
    /// relative HOME resolves under the repo, not the caller's.
    #[tokio::test]
    async fn the_holder_is_asked_in_the_profiles_store() {
        let (repo, path) = bound_and_running();
        let web = AgentLabel::parse("web").unwrap();
        set(
            repo.path(),
            &web,
            &["web", "--repo", &path, "--env", "HOME=.h"],
        );
        let root = dunce::canonicalize(repo.path()).unwrap();
        let launch = read_repo(repo.path()).agents[&web].launch.clone();
        let profile = ClaudeQuery::for_launch(&root, launch.as_ref());
        assert!(
            format!("{profile:?}").contains(&root.join(".h").to_string_lossy().to_string()),
            "{profile:?}"
        );
        asked();
        start_with(
            AgentStartArgs {
                name: "web".into(),
                repo: Some(repo.path().to_path_buf()),
                print: true,
            },
            Purpose::Preview,
            records_its_query,
            &NoApiCalls,
            &NoApiCalls,
            never_launched,
        )
        .await
        .unwrap();
        assert_eq!(asked(), [(true, profile.clone())]);

        std::fs::remove_file(repo.path().join(".clank/agents/web/state.json")).unwrap();
        let err = start_with(
            AgentStartArgs {
                name: "web".into(),
                repo: Some(repo.path().to_path_buf()),
                print: false,
            },
            Purpose::Start,
            records_its_query,
            &NoApiCalls,
            &NoApiCalls,
            never_launched,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("already has a live pane"),
            "{err:#}"
        );
        assert_eq!(asked(), [(false, profile)]);
    }

    /// A live pane runs the agent only when it has no bound session: the
    /// holder `agent start` asks about a fresh agent.
    fn a_fresh_copy_runs(
        session: Option<&Session>,
        _: &AgentLabel,
        _: &Path,
        _: ClaudeQuery,
    ) -> Holder {
        match session {
            None => Holder::Pane {
                session: "work".into(),
                tab: "proj".into(),
            },
            Some(_) => Holder::Nobody,
        }
    }

    /// The holder an unbound agent is asked about has no session; a live
    /// pane it names refuses the start, saying where, and nobody holding
    /// it lets the start go on.
    #[test]
    fn a_fresh_agent_with_a_live_pane_is_not_started_again() {
        let label = AgentLabel::parse("web").unwrap();
        let err = refuse_a_second_fresh_copy(
            a_fresh_copy_runs,
            &label,
            Path::new("/r"),
            ClaudeQuery::inherited("claude".into()),
        )
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(
            err.contains("already has a live pane") && err.contains("`work`"),
            "{err}"
        );
        refuse_a_second_fresh_copy(
            nobody_runs_it,
            &label,
            Path::new("/r"),
            ClaudeQuery::inherited("claude".into()),
        )
        .unwrap();
    }

    /// The real holder decision over a listing of `/r`'s tab: the
    /// caller's pane `web`, and a live `💤 web` pane while `web` and
    /// `💤 web` are both candidates.
    fn an_ambiguous_pane_may_run_it(
        session: Option<&Session>,
        label: &AgentLabel,
        repo: &Path,
        _: ClaudeQuery,
    ) -> Holder {
        session_holder::decide_over(
            &format!(
                r#"[{{"id":1,"title":"","terminal_command":"clank tui --repo {}","tab_id":0,"tab_name":"t"}},
                    {{"id":3,"title":"💤 web","tab_id":0,"tab_name":"t"}},
                    {{"id":5,"title":"web","tab_id":0,"tab_name":"t"}}]"#,
                repo.display()
            ),
            "terminal_5",
            session.map(|s| s.id.as_str()),
            label.as_str(),
            repo,
            ["web", "💤 web"].map(String::from).into(),
        )
    }

    /// A pane that may be the agent's refuses a fresh start, naming the
    /// pane, rather than reading as nobody.
    #[test]
    fn a_fresh_agent_beside_a_pane_that_may_be_it_is_not_started() {
        let label = AgentLabel::parse("web").unwrap();
        let err = refuse_a_second_fresh_copy(
            an_ambiguous_pane_may_run_it,
            &label,
            Path::new("/r"),
            ClaudeQuery::inherited("claude".into()),
        )
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(
            err.contains("cannot be known") && err.contains("terminal_3"),
            "{err}"
        );
    }

    const OLD_SESSION: &str = "01a156a7-f516-7dc0-8b58-520faf122796";

    struct NoApiCalls;

    fn never_launched(c: ComposedLaunch, _: Option<&Path>) -> anyhow::Result<()> {
        panic!("this start must launch nothing, launched {c:?}")
    }

    #[async_trait::async_trait(?Send)]
    impl crate::cli::agy_fork::Acp for NoApiCalls {
        async fn fork(
            &self,
            _: &crate::cli::agy_fork::Backend,
            source: &str,
        ) -> Result<serde_json::Value, crate::cli::fork_child::CallError> {
            panic!("this start must make no agy call, forked {source}")
        }
    }

    impl crate::cli::opencode_fork::Api for NoApiCalls {
        fn call(
            &self,
            _: &crate::cli::opencode_fork::Backend,
            method: &str,
            _: &str,
            _: Option<serde_json::Value>,
        ) -> Result<serde_json::Value, crate::cli::opencode_fork::CallError> {
            panic!("this start must make no OpenCode API call, made {method}")
        }

        fn stored(
            &self,
            _: &crate::cli::opencode_fork::Backend,
            _: &str,
        ) -> crate::cli::opencode_session::Stored {
            crate::cli::opencode_session::Stored::Unknown("no store in this test".into())
        }
    }

    /// A git repo whose `browser2` roster entry is `entry`, bound to a
    /// session of `bound_tool`.
    fn changed_tool(entry: &str, bound_tool: &str) -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        crate::git_plumbing::init_repo(repo.path()).unwrap();
        seed_repo_config(
            repo.path(),
            &format!(
                r#"{{ "agents": {{
                    "claude": {{ "tool": "claude", "role": "master" }},
                    "browser2": {entry}
                }} }}"#
            ),
        );
        let state = repo.path().join(".clank/agents/browser2/state.json");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::fs::write(
            &state,
            format!(
                r#"{{ "version": 1, "binding": {{ "id": "{OLD_SESSION}", "tool": "{bound_tool}",
                                   "updated_at": "2026-10-20T00:00:00Z" }} }}"#
            ),
        )
        .unwrap();
        repo
    }

    async fn next_start(repo: &Path, purpose: Purpose) -> ComposedLaunch {
        start_with(
            AgentStartArgs {
                name: "browser2".into(),
                repo: Some(repo.to_path_buf()),
                print: true,
            },
            purpose,
            nobody_runs_it,
            &NoApiCalls,
            &NoApiCalls,
            never_launched,
        )
        .await
        .unwrap()
        .expect("print returns the launch")
    }

    fn snapshot(repo: &Path) -> Vec<(String, String)> {
        let dir = repo.join(".clank/agents/browser2");
        let mut files: Vec<(String, String)> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read_to_string(e.path()).unwrap_or_default(),
                )
            })
            .collect();
        files.sort();
        files
    }

    #[tokio::test]
    async fn a_tool_changed_from_codex_to_claude_starts_claude_with_its_own_args() {
        let repo = changed_tool(
            r#"{ "tool": "claude", "role": "standby", "launch": { "args": ["--chrome"] } }"#,
            "codex",
        );
        let before = snapshot(repo.path());
        for purpose in [Purpose::Start, Purpose::Preview] {
            let launch = next_start(repo.path(), purpose).await;
            assert_eq!(launch.program, "claude", "{launch:?}");
            assert!(launch.args.iter().any(|a| a == "--chrome"), "{launch:?}");
            assert!(
                !launch.args.iter().any(|a| a.contains(OLD_SESSION)),
                "the codex session is not resumed: {launch:?}"
            );
            assert_eq!(
                launch.env_overrides.get("CLANK_AGENT").map(String::as_str),
                Some("browser2"),
                "a fresh session that binds as browser2: {launch:?}"
            );
        }
        assert_eq!(snapshot(repo.path()), before, "the binding is untouched");
    }

    #[tokio::test]
    async fn a_tool_changed_away_from_grok_never_takes_the_grok_path() {
        let repo = changed_tool(
            r#"{ "tool": "codex", "role": "standby", "launch": { "args": ["--no-daemon"] } }"#,
            "grok",
        );
        let launch = next_start(repo.path(), Purpose::Start).await;
        assert_eq!(launch.program, "codex", "{launch:?}");
        assert!(launch.args.iter().any(|a| a == "--no-daemon"), "{launch:?}");
        assert!(!launch.args.iter().any(|a| a.contains(OLD_SESSION)));
    }

    #[tokio::test]
    async fn an_older_tools_fork_intent_neither_runs_nor_is_consumed() {
        let repo = changed_tool(
            r#"{ "tool": "claude", "role": "standby", "launch": { "args": ["--chrome"] } }"#,
            "codex",
        );
        let label = AgentLabel::parse("browser2").unwrap();
        crate::cli::fork::save_fork_spec(
            repo.path(),
            &label,
            &crate::cli::fork::ForkSpec {
                fork_request: None,
                tool: Tool::Codex,
                from_session: Some("01a156a7-0000-7000-8000-00000000f0f0".into()),
                prompt: "forked".into(),
                grok: None,
            },
        )
        .unwrap();
        let launch = next_start(repo.path(), Purpose::Start).await;
        assert_eq!(launch.program, "claude", "{launch:?}");
        assert!(
            !launch.args.iter().any(|a| a.contains("f0f0")),
            "{launch:?}"
        );
        assert!(crate::cli::fork::fork_spec_path(repo.path(), &label).exists());
    }

    #[tokio::test]
    async fn an_unbound_agents_fork_intent_for_another_tool_is_set_aside() {
        let repo = changed_tool(
            r#"{ "tool": "claude", "role": "standby", "launch": { "args": ["--chrome"] } }"#,
            "claude",
        );
        let label = AgentLabel::parse("browser2").unwrap();
        std::fs::remove_file(repo.path().join(".clank/agents/browser2/state.json")).unwrap();
        crate::cli::fork::save_fork_spec(
            repo.path(),
            &label,
            &crate::cli::fork::ForkSpec {
                fork_request: None,
                tool: Tool::Codex,
                from_session: Some("01a156a7-0000-7000-8000-00000000f0f0".into()),
                prompt: "forked".into(),
                grok: None,
            },
        )
        .unwrap();
        let launch = next_start(repo.path(), Purpose::Start).await;
        assert_eq!(launch.program, "claude", "{launch:?}");
        assert!(launch.args.iter().any(|a| a == "--chrome"), "{launch:?}");
        assert!(crate::cli::fork::fork_spec_path(repo.path(), &label).exists());
    }

    /// codex on e112390: a Grok fork intent left from an earlier switch,
    /// under a Codex binding, now configured Grok again.
    #[tokio::test]
    async fn switching_back_to_grok_retires_the_old_grok_fork_and_the_fresh_session_binds() {
        let repo = changed_tool(r#"{ "tool": "grok", "role": "standby" }"#, "codex");
        let label = AgentLabel::parse("browser2").unwrap();
        crate::cli::fork::save_fork_spec(
            repo.path(),
            &label,
            &crate::cli::fork::ForkSpec {
                fork_request: None,
                tool: Tool::Grok,
                from_session: Some("019a0000-0000-7000-8000-000000000010".into()),
                prompt: "older Grok fork intent".into(),
                grok: Some(crate::cli::fork::GrokForkIntent {
                    source_cwd: repo.path().into(),
                    child_id: "019a0000-0000-7000-8000-000000000011".into(),
                    prepared: true,
                }),
            },
        )
        .unwrap();
        let intent = crate::cli::fork::fork_spec_path(repo.path(), &label);

        let launch = next_start(repo.path(), Purpose::Preview).await;
        assert_eq!(launch.program, "grok");
        assert!(
            !launch.args.iter().any(|a| a.contains("000000000011")),
            "{launch:?}"
        );
        assert!(intent.exists(), "a preview retires nothing");

        let old = crate::agent_store::binding(repo.path(), &label).unwrap();
        let superseded = superseded_session(Tool::Grok, old.as_ref());
        assert!(superseded.is_some());
        let chosen = fork_intent(repo.path(), &label, Tool::Grok, superseded, false).unwrap();
        assert!(chosen.is_none(), "set aside");
        assert!(!intent.exists(), "a real start retires it");

        let fresh =
            clank_core::ids::SessionId::parse("019a0000-0000-7000-8000-000000000012").unwrap();
        crate::agent_store::bind_session_to_agent(repo.path(), &label, Tool::Grok, &fresh).unwrap();
        let now = crate::agent_store::binding(repo.path(), &label)
            .unwrap()
            .unwrap();
        assert_eq!(now.tool, Tool::Grok);
        assert_eq!(
            superseded_session(Tool::Grok, Some(&now)),
            None,
            "the switch is done"
        );
    }

    #[test]
    fn a_matching_fork_intent_is_followed_and_kept() {
        let repo = changed_tool(r#"{ "tool": "codex", "role": "standby" }"#, "codex");
        let label = AgentLabel::parse("browser2").unwrap();
        std::fs::remove_file(repo.path().join(".clank/agents/browser2/state.json")).unwrap();
        let spec = crate::cli::fork::ForkSpec {
            fork_request: None,
            tool: Tool::Codex,
            from_session: None,
            prompt: "forked".into(),
            grok: None,
        };
        crate::cli::fork::save_fork_spec(repo.path(), &label, &spec).unwrap();
        let chosen = fork_intent(repo.path(), &label, Tool::Codex, None, false).unwrap();
        assert_eq!(chosen.map(|s| s.prompt), Some("forked".into()));
        assert!(crate::cli::fork::fork_spec_path(repo.path(), &label).exists());
    }

    #[tokio::test]
    async fn a_matching_tool_still_resumes_its_session() {
        let repo = changed_tool(
            r#"{ "tool": "codex", "role": "standby", "launch": { "args": ["--no-daemon"] } }"#,
            "codex",
        );
        let launch = next_start(repo.path(), Purpose::Start).await;
        assert_eq!(launch.program, "codex");
        assert!(
            launch.args.iter().any(|a| a.contains(OLD_SESSION)),
            "{launch:?}"
        );
    }

    #[test]
    fn agent_list_shows_the_tool_the_next_start_switches_to() {
        let label = AgentLabel::parse("browser2").unwrap();
        let session: Session = serde_json::from_str(&format!(
            r#"{{ "id": "{OLD_SESSION}", "tool": "codex", "updated_at": "x" }}"#
        ))
        .unwrap();
        let changed =
            AgentRow::from_join(&label, "standby", "standby", Tool::Claude, Some(&session));
        assert_eq!(changed.tool_shown(), "codex → claude next start");
        let same = AgentRow::from_join(&label, "standby", "standby", Tool::Codex, Some(&session));
        assert_eq!(same.tool_shown(), "codex");
        let unbound = AgentRow::from_join(&label, "standby", "standby", Tool::Claude, None);
        assert_eq!(unbound.tool_shown(), "claude");
    }

    #[test]
    fn the_shown_command_line_parses_back_to_the_same_arguments() {
        let launch = LaunchConfig {
            command: None,
            args: AWKWARD.map(String::from).to_vec(),
            env: Default::default(),
            ..Default::default()
        };
        let shown = describe_launch(Tool::Codex, Some(&launch));
        let line = shown.lines().find_map(|l| l.strip_prefix("args:")).unwrap();
        assert_eq!(shell_words::split(line).unwrap(), AWKWARD);
        let composed = ComposedLaunch {
            program: "codex".into(),
            args: launch.args.clone(),
            env_overrides: Default::default(),
            env_unset: Default::default(),
        };
        assert_eq!(
            shell_words::split(&composed_line(&composed)).unwrap()[1..],
            AWKWARD
        );
    }

    // ── agent set-review ─────────────────────────────────────

    #[test]
    fn set_repo_review_flips_tier_both_ways_preserving_other_fields() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "codex": { "tool": "codex", "role": "commit", "initial_prompt": "go" }
            } }"#,
        );
        let codex = AgentLabel::parse("codex").unwrap();
        // commit -> gate
        set_repo_review(repo.path(), &codex, ReviewKind::Gate).unwrap();
        let parsed = read_repo(repo.path());
        assert_eq!(parsed.agents[&codex].role, RosterRole::Gate);
        // other fields preserved, master untouched
        assert_eq!(parsed.agents[&codex].initial_prompt.as_deref(), Some("go"));
        assert_eq!(
            parsed.agents[&AgentLabel::parse("claude").unwrap()].role,
            RosterRole::Master
        );
        // gate -> commit
        set_repo_review(repo.path(), &codex, ReviewKind::Commit).unwrap();
        assert_eq!(
            read_repo(repo.path()).agents[&codex].role,
            RosterRole::Commit
        );
    }

    #[test]
    fn set_repo_review_moves_into_standby_and_back_into_a_tier() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "codex": { "tool": "codex", "role": "commit" }
            } }"#,
        );
        let codex = AgentLabel::parse("codex").unwrap();
        set_repo_review(repo.path(), &codex, ReviewKind::Standby).unwrap();
        assert_eq!(
            read_repo(repo.path()).agents[&codex].role,
            RosterRole::Standby
        );
        let tiers = crate::agent_store::load_reviewer_tiers(repo.path()).unwrap();
        assert!(tiers.commit.is_empty(), "standby left the commit tier");
        set_repo_review(repo.path(), &codex, ReviewKind::Commit).unwrap();
        let tiers = crate::agent_store::load_reviewer_tiers(repo.path()).unwrap();
        assert_eq!(tiers.commit, [codex], "back into the commit tier");
    }

    #[test]
    fn set_repo_review_refuses_master() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": { "claude": { "tool": "claude", "role": "master" } } }"#,
        );
        let claude = AgentLabel::parse("claude").unwrap();
        let err = set_repo_review(repo.path(), &claude, ReviewKind::Gate).unwrap_err();
        let msg = format!("{err:#}");
        // Points only at the command that exists (promote), never `demote`.
        assert!(
            msg.contains("is the master") && msg.contains("clank agent make-master"),
            "{msg}"
        );
        assert!(
            !msg.contains("agent demote"),
            "must not suggest a nonexistent command: {msg}"
        );
        // Master role unchanged.
        assert_eq!(
            read_repo(repo.path()).agents[&claude].role,
            RosterRole::Master
        );
    }

    #[test]
    fn set_repo_review_errors_when_not_on_roster() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": { "claude": { "tool": "claude", "role": "master" } } }"#,
        );
        let phantom = AgentLabel::parse("phantom").unwrap();
        let err = set_repo_review(repo.path(), &phantom, ReviewKind::Commit).unwrap_err();
        assert!(format!("{err:#}").contains("not on this repo's roster"));
    }

    #[test]
    fn set_repo_review_no_op_when_already_at_tier() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "codex": { "tool": "codex", "role": "commit" }
            } }"#,
        );
        let codex = AgentLabel::parse("codex").unwrap();
        set_repo_review(repo.path(), &codex, ReviewKind::Commit).unwrap();
        assert_eq!(
            read_repo(repo.path()).agents[&codex].role,
            RosterRole::Commit
        );
    }

    // ── agent remove ─────────────────────────────────────────

    #[test]
    fn remove_repo_agent_drops_from_roster() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "codex": { "tool": "codex", "role": "commit" }
            } }"#,
        );
        let codex = AgentLabel::parse("codex").unwrap();
        remove_repo_agent(repo.path(), &codex).unwrap();
        let parsed = read_repo(repo.path());
        assert!(!parsed.agents.contains_key(&codex));
        assert!(
            parsed
                .agents
                .contains_key(&AgentLabel::parse("claude").unwrap())
        );
    }

    #[test]
    fn remove_repo_agent_errors_when_not_on_roster() {
        let repo = tempfile::tempdir().unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": { "claude": { "tool": "claude", "role": "master" } } }"#,
        );
        let phantom = AgentLabel::parse("phantom").unwrap();
        let err = remove_repo_agent(repo.path(), &phantom).unwrap_err();
        assert!(format!("{err:#}").contains("not on this repo's roster"));
    }

    /// The library round trip touches only the user's config: no repo is
    /// named, found or written.
    #[test]
    fn the_library_lives_in_the_users_config_only() {
        let home = tempfile::tempdir().unwrap();
        let label = AgentLabel::parse("web").unwrap();
        let desc = AgentDescription {
            tool: Tool::Codex,
            launch: build_launch(
                None,
                vec!["--no-daemon".into()],
                Default::default(),
                None,
                None,
            ),
            initial_prompt: None,
        };
        declare_global_agent(home.path(), &label, desc.clone()).unwrap();
        assert_eq!(
            read_user_config(home.path()).unwrap().agents.get(&label),
            Some(&desc)
        );
        print_library(home.path(), false).unwrap();
        print_library(home.path(), true).unwrap();
        remove_global_agent(home.path(), &label).unwrap();
        assert!(read_user_config(home.path()).unwrap().agents.is_empty());
        let entries: Vec<_> = walk(home.path());
        assert_eq!(
            entries,
            [".clank", ".clank/config.json", ".clank/config.lock"].map(String::from)
        );

        fn walk(root: &Path) -> Vec<String> {
            let mut out = Vec::new();
            let mut stack = vec![root.to_path_buf()];
            while let Some(dir) = stack.pop() {
                for e in std::fs::read_dir(&dir).unwrap().flatten() {
                    let p = e.path();
                    out.push(p.strip_prefix(root).unwrap().display().to_string());
                    if p.is_dir() {
                        stack.push(p);
                    }
                }
            }
            out.sort();
            out
        }
    }

    #[test]
    fn remove_global_agent_scrubs_team_templates() {
        use crate::cli::teams_config::{TeamMember, TeamRef, TeamRoster};
        let home = tempfile::tempdir().unwrap();
        let mut cfg = crate::cli::teams_config::UserConfigFile::default();
        cfg.agents
            .insert(AgentLabel::parse("codex").unwrap(), desc(Tool::Codex));
        let mut dev: TeamRoster = BTreeMap::new();
        // A ref by key, plus an aliased ref pointing at the same
        // library agent — both must be scrubbed.
        dev.insert(
            AgentLabel::parse("codex").unwrap(),
            TeamMember::Ref(TeamRef {
                agent: None,
                role: RosterRole::Commit,
            }),
        );
        dev.insert(
            AgentLabel::parse("reviewer").unwrap(),
            TeamMember::Ref(TeamRef {
                agent: Some(AgentLabel::parse("codex").unwrap()),
                role: RosterRole::Gate,
            }),
        );
        // An inline member is self-contained — it must survive.
        dev.insert(
            AgentLabel::parse("keep").unwrap(),
            TeamMember::Inline(RosterAgent::from_description(
                desc(Tool::Claude),
                RosterRole::Master,
            )),
        );
        cfg.teams.insert("dev".to_string(), dev);
        std::fs::create_dir_all(home.path().join(".clank")).unwrap();
        std::fs::write(
            home.path().join(".clank/config.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();

        let codex = AgentLabel::parse("codex").unwrap();
        remove_global_agent(home.path(), &codex).unwrap();
        let back = read_user_config(home.path()).unwrap();
        assert!(!back.agents.contains_key(&codex));
        let dev = back.teams.get("dev").unwrap();
        assert!(!dev.contains_key(&codex), "ref by key must be scrubbed");
        assert!(
            !dev.contains_key(&AgentLabel::parse("reviewer").unwrap()),
            "aliased ref to the removed agent must be scrubbed"
        );
        assert!(
            dev.contains_key(&AgentLabel::parse("keep").unwrap()),
            "inline member must survive"
        );
    }

    /// A daemon-hosted Codex runs its hooks in another pane's
    /// environment, so every way clank starts Codex leaves the daemon
    /// out, once, whatever the profile says, and no other tool gets
    /// the flag.
    #[test]
    fn every_codex_launch_runs_outside_the_daemon() {
        let count = |c: &ComposedLaunch| c.args.iter().filter(|a| *a == "--no-daemon").count();
        let profiled = LaunchConfig {
            args: vec![
                "--no-daemon".into(),
                "--disable".into(),
                "shell_snapshot".into(),
            ],
            ..Default::default()
        };
        let wt = Path::new("/repo/.clank/worktrees/w");
        for tool in [Tool::Claude, Tool::Codex, Tool::OpenCode] {
            let want = usize::from(tool == Tool::Codex);
            for launch in [None, Some(profiled.clone())] {
                let desc = desc_with(tool, launch.clone());
                let profile_has = usize::from(launch.is_some());
                let expected = want.max(profile_has);
                let fresh = compose_bootstrap_launch(Path::new("/repo"), &lbl("p"), &desc).unwrap();
                assert_eq!(count(&fresh), expected, "{tool:?} fresh: {:?}", fresh.args);
                let session = Session {
                    tool,
                    ..codex_session()
                };
                let resumed = compose_launch(
                    Path::new("/repo"),
                    &lbl("p"),
                    &session,
                    launch.as_ref(),
                    None,
                );
                assert_eq!(
                    count(&resumed),
                    expected,
                    "{tool:?} resume: {:?}",
                    resumed.args
                );
                // An OpenCode fork with a source is prepared, not composed here.
                let spec = crate::cli::fork::ForkSpec {
                    fork_request: None,
                    grok: None,
                    tool,
                    from_session: (tool != Tool::OpenCode).then(|| "src-session".into()),
                    prompt: "orient".into(),
                };
                let forked = compose_fork_launch(
                    &lbl("p"),
                    &spec,
                    &desc,
                    wt,
                    &crate::agent_env::StoreCaller::Home(None),
                );
                assert_eq!(count(&forked), expected, "{tool:?} fork: {:?}", forked.args);
            }
        }
    }

    #[test]
    fn compose_launch_appends_initial_prompt_when_set() {
        let s = claude_session();
        let c = compose_launch(
            Path::new("/repo"),
            &lbl("tester"),
            &s,
            None,
            Some("custom prompt"),
        );
        assert_eq!(
            c.args.last().map(|s| s.as_str()),
            Some("custom prompt"),
            "trailing arg should be the prompt; got: {:?}",
            c.args
        );
    }

    #[test]
    fn session_name_leads_with_the_worktree_then_the_label() {
        // A worktree, a clone and a plain checkout all name themselves
        // by their directory — the same string the zellij tab carries.
        assert_eq!(
            session_display_name(
                Path::new("/Users/x/src/frostsnap-ci/.clank/worktrees/recovery-scan"),
                &lbl("kimi")
            ),
            "recovery-scan · kimi"
        );
        assert_eq!(
            session_display_name(Path::new("/Users/x/src/clank"), &lbl("claude")),
            "clank · claude"
        );
        // The label is what keeps a shared worktree's sessions apart:
        // master and every reviewer live in the same directory.
        assert_ne!(
            session_display_name(Path::new("/r/wt"), &lbl("claude")),
            session_display_name(Path::new("/r/wt"), &lbl("codex"))
        );
    }

    #[test]
    fn only_claude_takes_the_name_as_a_flag() {
        // Verified against the installed binaries: claude has
        // top-level `-n, --name`; opencode's `--title` exists only on
        // its non-interactive `run`; codex has none.
        for tool in [Tool::Claude, Tool::Codex, Tool::OpenCode, Tool::Grok] {
            let mut args = Vec::new();
            set_session_name(tool, &mut args, "wt · a");
            let prompt = name_led_prompt(tool, "wt · a", "do the thing".to_string());
            if tool == Tool::Claude {
                assert_eq!(args, vec!["-n".to_string(), "wt · a".to_string()]);
                // Named outright, so its prompt is left alone.
                assert_eq!(prompt, "do the thing");
            } else {
                assert!(args.is_empty(), "{tool:?} has no name flag to pass");
                // Derived from the opening message, so the name leads.
                assert!(
                    prompt.starts_with("wt · a"),
                    "{tool:?} prompt must lead with the name: {prompt}"
                );
                assert!(prompt.ends_with("do the thing"));
            }
        }
    }

    #[test]
    fn a_fork_is_named_for_the_fork_not_the_session_it_came_from() {
        // The headline case: `clank fork` is where a session most
        // needs its own name, because a forked session otherwise
        // inherits the SOURCE's — the one name guaranteed to be wrong.
        let wt = Path::new("/repo/.clank/worktrees/recovery-scan");
        let orient = "You are `kimi` in worktree `recovery-scan`…";

        // claude takes it as a flag, so the prompt is untouched.
        let spec = crate::cli::fork::ForkSpec {
            fork_request: None,
            grok: None,
            tool: Tool::Claude,
            from_session: Some("src-session".into()),
            prompt: orient.into(),
        };
        let c = compose_fork_launch(
            &lbl("kimi"),
            &spec,
            &desc_with(Tool::Claude, None),
            wt,
            &crate::agent_env::StoreCaller::Home(None),
        );
        let n = c
            .args
            .iter()
            .position(|a| a == "-n")
            .expect("fork is named");
        assert_eq!(c.args[n + 1], "recovery-scan · kimi");
        assert!(c.args.iter().any(|a| a == orient));

        // codex derives it, so the name must LEAD — the orientation
        // prompt opens "You are `kimi` in worktree …", which buries the
        // fork name where truncation cuts it off. A prepared OpenCode
        // child is named the same way, through its resume launch.
        let tool = Tool::Codex;
        let spec = crate::cli::fork::ForkSpec {
            fork_request: None,
            grok: None,
            tool,
            from_session: Some("src-session".into()),
            prompt: orient.into(),
        };
        let c = compose_fork_launch(
            &lbl("kimi"),
            &spec,
            &desc_with(tool, None),
            wt,
            &crate::agent_env::StoreCaller::Home(None),
        );
        let prompt = c.args.last().expect("a prompt");
        assert!(
            prompt.starts_with("recovery-scan · kimi"),
            "{tool:?} fork prompt must lead with the fork name: {prompt}"
        );
        assert!(
            prompt.ends_with(orient),
            "orientation is preserved: {prompt}"
        );
        assert!(
            !c.args.iter().any(|a| a == "-n"),
            "{tool:?} has no name flag"
        );
    }

    #[test]
    fn a_resumed_session_is_named_again() {
        // Deliberate: nothing can read a session's current name back,
        // so setting it only on first launch would leave every session
        // created before this permanently mis-titled — which is the
        // reported problem, not a hypothetical.
        let s = claude_session();
        let c = compose_launch(Path::new("/repo"), &lbl("tester"), &s, None, None);
        let n = c
            .args
            .iter()
            .position(|a| a == "-n")
            .expect("named on resume");
        assert_eq!(c.args[n + 1], "repo · tester");
    }

    #[test]
    fn compose_launch_omits_prompt_when_none() {
        let s = claude_session();
        let c = compose_launch(Path::new("/repo"), &lbl("tester"), &s, None, None);
        // No prompt is appended. The trailing pair is the session
        // NAME clank always sets for claude, so "last arg" no longer
        // distinguishes prompt from no-prompt — assert on the absence.
        assert_eq!(
            c.args,
            vec![
                "--resume",
                "aaaaaaaa-1111-2222-3333-444444444444",
                "-n",
                "repo · tester"
            ],
            "no trailing prompt should be appended; got: {:?}",
            c.args
        );
    }

    #[test]
    fn compose_launch_codex_prompt_is_final_positional_after_cd() {
        // For codex, --cd <repo> comes from session_restore_args
        // BEFORE the prompt. The prompt is the final positional.
        let s = codex_session();
        let c = compose_launch(Path::new("/repo"), &lbl("tester"), &s, None, Some("ack"));
        // Expected: ["resume", "<id>", "--cd", "/repo", "ack"]
        // codex has no name flag, so the prompt carries the name.
        let prompt = "repo · tester — ack";
        assert_eq!(c.args.last().map(|s| s.as_str()), Some(prompt));
        // --cd <repo> appears before the prompt.
        let cd_pos = c.args.iter().position(|s| s == "--cd").unwrap();
        let prompt_pos = c.args.iter().position(|s| s == prompt).unwrap();
        assert!(
            cd_pos < prompt_pos,
            "--cd must come before prompt; argv: {:?}",
            c.args
        );
    }

    #[test]
    fn compose_launch_grok_auto_start_carries_the_arming_prompt() {
        // End-to-end shape of the grok-first-turn-orchestration fix:
        // a grok session started under effective auto-on composes a
        // launch that reaches the native guard before requesting a handoff.
        let session = grok_session();
        let prompt = resolve_initial_prompt(None, AutoMode::On, session.tool)
            .expect("auto-on default prompt");
        let c = compose_launch(
            Path::new("/repo"),
            &lbl("tester"),
            &session,
            None,
            Some(&prompt),
        );
        let last = c.args.last().map(|s| s.as_str()).unwrap_or("");
        assert!(
            last.contains("clank wait") && last.contains("End your turn"),
            "the composed grok launch must instruct arming: {:?}",
            c.args
        );
    }

    // ── resolve_initial_prompt policy tests ────────────────────

    #[test]
    fn resolve_initial_prompt_uses_declaration_field_when_set() {
        let out = resolve_initial_prompt(Some("foo"), AutoMode::Off, Tool::Claude);
        assert_eq!(out, Some("foo".to_string()));
    }

    #[test]
    fn resolve_initial_prompt_uses_default_when_auto_on_and_declaration_unset() {
        // Pinned: exact equality against the constant so a future
        // tweak to DEFAULT_AUTO_PROMPT fails the test deliberately.
        for tool in [Tool::Claude, Tool::Codex] {
            let out = resolve_initial_prompt(None, AutoMode::On, tool);
            assert_eq!(out, Some("Session resumed.".to_string()));
        }
        assert_eq!(
            resolve_initial_prompt(None, AutoMode::On, Tool::OpenCode),
            None,
            "OpenCode's plugin waits without a model turn"
        );
    }

    #[test]
    fn resolve_initial_prompt_grok_default_reaches_native_guard() {
        let out = resolve_initial_prompt(None, AutoMode::On, Tool::Grok).unwrap();
        assert_eq!(out, DEFAULT_AUTO_PROMPT_GROK);
        assert!(out.contains("End your turn"));
        assert!(out.contains("clank wait"));
        assert!(!out.contains("background: true"));
    }

    /// A fresh or resumed agy launch arms through its first Stop: agy runs
    /// no SessionStart on a resumed conversation, so this turn is the one
    /// that reaches the Stop hook.
    #[test]
    fn resolve_initial_prompt_agy_default_reaches_the_stop_that_arms() {
        let out = resolve_initial_prompt(None, AutoMode::On, Tool::Agy).unwrap();
        assert_eq!(out, DEFAULT_AUTO_PROMPT_AGY);
        assert!(out.contains("End your turn"));
        assert!(out.contains("clank wait"));
        assert_eq!(resolve_initial_prompt(None, AutoMode::Off, Tool::Agy), None);
    }

    #[test]
    fn resolve_initial_prompt_returns_none_when_auto_off_and_declaration_unset() {
        for tool in [Tool::Claude, Tool::Codex, Tool::Grok] {
            let out = resolve_initial_prompt(None, AutoMode::Off, tool);
            assert_eq!(out, None);
        }
    }

    #[test]
    fn resolve_initial_prompt_declaration_wins_over_auto_default() {
        // Including for grok: an explicit prompt overrides the arming
        // default too. OpenCode has no default, but a configured prompt
        // still reaches it.
        for tool in [Tool::Claude, Tool::Codex, Tool::Grok, Tool::OpenCode] {
            let out = resolve_initial_prompt(Some("custom"), AutoMode::On, tool);
            assert_eq!(out, Some("custom".to_string()));
        }
    }

    #[test]
    fn resolve_initial_prompt_empty_declaration_string_disables_prompt() {
        // Ruthless 0fe1567 pin: Some("") is the explicit-disable
        // escape hatch. Without this, the only way to opt out of
        // the auto_mode default would be to disable auto_mode
        // itself — coupling two unrelated concerns. Grok included.
        for tool in [Tool::Claude, Tool::Codex, Tool::Grok] {
            let out = resolve_initial_prompt(Some(""), AutoMode::On, tool);
            assert_eq!(out, None);
        }
    }

    // ── compose_bootstrap_launch policy tests ─────────────────
    // Plan: agent-start-bootstraps-missing-skeleton.

    fn kimi_desc(initial_prompt: Option<&str>) -> AgentDescription {
        AgentDescription {
            initial_prompt: initial_prompt.map(String::from),
            ..desc_with(
                Tool::OpenCode,
                Some(LaunchConfig {
                    command: None,
                    args: vec!["--model".into(), "moonshotai/kimi-k3".into()],
                    env: Default::default(),
                    ..Default::default()
                }),
            )
        }
    }

    /// An unbound agent's launch, with auto mode pinned off so the user's
    /// own default cannot add a prompt.
    fn unbound_launch(
        repo: &Path,
        name: &str,
        desc: &AgentDescription,
        fork: Option<&crate::cli::fork::ForkSpec>,
        print: bool,
    ) -> anyhow::Result<ComposedLaunch> {
        unbound_launch_with(repo, name, desc, fork, print, &OpenCode::recorded())
    }

    fn unbound_launch_with(
        repo: &Path,
        name: &str,
        desc: &AgentDescription,
        fork: Option<&crate::cli::fork::ForkSpec>,
        print: bool,
        opencode: &dyn crate::cli::opencode_fork::Api,
    ) -> anyhow::Result<ComposedLaunch> {
        let cfg = AgentConfig {
            auto_mode: Some(AutoMode::Off),
            ..Default::default()
        };
        compose_unbound_launch(
            repo,
            &label(name),
            desc,
            Some(&cfg),
            None,
            fork,
            print,
            opencode,
        )
    }

    fn session_arg(c: &ComposedLaunch) -> Option<&str> {
        let at = c.args.iter().position(|a| a == "--session")?;
        c.args.get(at + 1).map(String::as_str)
    }

    fn binding(repo: &Path, name: &str) -> Option<Session> {
        crate::agent_store::binding(repo, &label(name)).unwrap()
    }

    /// `ses_` + 12 hex + 14 base62, as `ses_039d60658ffe0RPgue3noZ0Qqf`.
    fn is_opencode_session_id(id: &str) -> bool {
        id.strip_prefix("ses_").is_some_and(|rest| {
            rest.len() == 26
                && rest[..12]
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                && rest[12..].bytes().all(|b| b.is_ascii_alphanumeric())
        })
    }

    #[test]
    fn a_fresh_opencode_agent_is_bound_before_it_launches() {
        let repo = tempfile::tempdir().unwrap();
        let opencode = OpenCode::recorded();
        let c = unbound_launch_with(
            repo.path(),
            "kimi",
            &kimi_desc(None),
            None,
            false,
            &opencode,
        )
        .unwrap();
        let id = session_arg(&c).expect("--session").to_string();
        assert!(is_opencode_session_id(&id), "{id}");
        let bound = binding(repo.path(), "kimi").expect("bound before the launch runs");
        assert_eq!(
            (bound.tool, bound.id.as_str()),
            (Tool::OpenCode, id.as_str())
        );
        assert!(
            opencode.has(&id),
            "OpenCode created the session before it was bound"
        );
        assert_eq!(c.program, "opencode");
        assert_eq!(
            c.args,
            ["--model", "moonshotai/kimi-k3", "--session", id.as_str()],
            "no prompt: nothing asks the model to bind"
        );
        assert_eq!(
            c.env_overrides
                .get(crate::agent_env::ENV_CLANK_BOOTSTRAP_SESSION),
            Some(&id),
            "the plugin arms this session's wait"
        );
    }

    #[test]
    fn a_launch_that_fails_to_exec_keeps_its_fork_intent() {
        let repo = tempfile::tempdir().unwrap();
        let name = label("kimi");
        let spec = crate::cli::fork::ForkSpec {
            grok: None,
            tool: Tool::OpenCode,
            from_session: Some("ses_039d60658ffe0RPgue3noZ0Qqf".into()),
            prompt: "Review the parallel fork plan.".into(),
            fork_request: Some(crate::cli::fork::ForkRequest {
                child_id: Some("ses_039d60658ffe0RPgue3noZ0Qqg".into()),
            }),
        };
        crate::cli::fork::save_fork_spec(repo.path(), &name, &spec).unwrap();
        let failed = launch_consuming_fork(repo.path(), &name, true, || {
            Err(anyhow::anyhow!("No such file or directory"))
        });
        assert!(failed.is_err());
        let kept = crate::cli::fork::take_fork_spec(repo.path(), &name).unwrap();
        assert_eq!(kept.as_ref().map(|s| &s.prompt), Some(&spec.prompt));
        assert_eq!(
            kept.and_then(|s| s.fork_request)
                .and_then(|o| o.child_id)
                .as_deref(),
            Some("ses_039d60658ffe0RPgue3noZ0Qqg")
        );

        crate::cli::fork::save_fork_spec(repo.path(), &name, &spec).unwrap();
        launch_consuming_fork(repo.path(), &name, true, || Ok(())).unwrap();
        assert!(
            crate::cli::fork::take_fork_spec(repo.path(), &name)
                .unwrap()
                .is_none(),
            "a launch that runs owns the orientation"
        );
    }

    #[test]
    fn auto_mode_sends_a_fresh_opencode_agent_no_prompt() {
        let repo = tempfile::tempdir().unwrap();
        let cfg = AgentConfig {
            auto_mode: Some(AutoMode::On),
            ..Default::default()
        };
        let c = compose_unbound_launch(
            repo.path(),
            &label("kimi"),
            &kimi_desc(None),
            Some(&cfg),
            None,
            None,
            false,
            &OpenCode::recorded(),
        )
        .unwrap();
        assert!(
            !c.args.iter().any(|a| a == "--prompt"),
            "an acknowledgement would spend a model turn: {:?}",
            c.args
        );
    }

    #[test]
    fn a_configured_prompt_still_reaches_a_fresh_opencode_agent() {
        // opencode's TUI positional is a PROJECT PATH, so the prompt rides
        // behind `--prompt`, and its title derives from it.
        let repo = tempfile::tempdir().unwrap();
        let c = unbound_launch(
            repo.path(),
            "kimi",
            &kimi_desc(Some("Read the plan.")),
            None,
            false,
        )
        .unwrap();
        let place = repo.path().file_name().unwrap().to_string_lossy();
        assert_eq!(
            c.args[c.args.len() - 2..],
            [
                "--prompt".to_string(),
                format!("{place} · kimi — Read the plan.")
            ]
        );
    }

    #[test]
    fn concurrent_fresh_starts_share_one_opencode_session() {
        let repo = tempfile::tempdir().unwrap();
        let opencode = OpenCode::recorded();
        let ids: Vec<String> = std::thread::scope(|s| {
            let starts: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        let c = unbound_launch_with(
                            repo.path(),
                            "kimi",
                            &kimi_desc(None),
                            None,
                            false,
                            &opencode,
                        )
                        .unwrap();
                        session_arg(&c).unwrap().to_string()
                    })
                })
                .collect();
            starts.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let bound = binding(repo.path(), "kimi").unwrap();
        assert!(
            ids.iter().all(|id| id == bound.id.as_str()),
            "{ids:?} vs {bound:?}"
        );
        assert_eq!(opencode.created(), 1, "later starts find the binding");
        assert_eq!(
            opencode.markers.lock().unwrap().len(),
            1,
            "only the start that bound it tells OpenCode"
        );
    }

    #[test]
    fn an_opencode_binding_that_cannot_be_recorded_launches_nothing() {
        let repo = tempfile::tempdir().unwrap();
        let config = repo.path().join(".clank/agents/kimi/state.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "{ not json").unwrap();
        let err = unbound_launch_with(
            repo.path(),
            "kimi",
            &kimi_desc(None),
            None,
            false,
            &NoApiCalls,
        )
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(
            err.contains("`kimi` was not launched") && err.contains("is malformed"),
            "{err}"
        );
        assert_eq!(std::fs::read_to_string(&config).unwrap(), "{ not json");

        let claude = r#"{ "version": 1, "binding": { "id": "01a156a7-f516-7dc0-8b58-520faf122796",
                         "tool": "claude", "updated_at": "2026-10-20T00:00:00Z" } }"#;
        std::fs::write(&config, claude).unwrap();
        let err = unbound_launch_with(
            repo.path(),
            "kimi",
            &kimi_desc(None),
            None,
            false,
            &NoApiCalls,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("was bound to claude session"),
            "a binding that appeared after the start read none is not replaced: {err:#}"
        );
        assert_eq!(std::fs::read_to_string(&config).unwrap(), claude);
    }

    #[tokio::test]
    async fn an_opencode_agent_started_again_resumes_its_recorded_session() {
        let repo = changed_tool(r#"{ "tool": "opencode", "role": "standby" }"#, "claude");
        std::fs::remove_file(repo.path().join(".clank/agents/browser2/state.json")).unwrap();
        let before = snapshot(repo.path());
        let preview = next_start(repo.path(), Purpose::Start).await;
        assert!(
            is_opencode_session_id(session_arg(&preview).unwrap()),
            "{preview:?}"
        );
        assert_eq!(snapshot(repo.path()), before, "--print records nothing");

        let first = unbound_launch(
            repo.path(),
            "browser2",
            &desc_with(Tool::OpenCode, None),
            None,
            false,
        )
        .unwrap();
        let id = session_arg(&first).unwrap();
        let again = next_start(repo.path(), Purpose::Start).await;
        assert_eq!(session_arg(&again), Some(id), "{again:?}");

        crate::agent_store::set_auto_mode(repo.path(), &label("browser2"), AutoMode::On).unwrap();
        let auto = next_start(repo.path(), Purpose::Start).await;
        assert_eq!(session_arg(&auto), Some(id), "{auto:?}");
        assert!(
            !auto.args.iter().any(|a| a == "--prompt"),
            "auto mode sends a resumed OpenCode agent no acknowledgement: {auto:?}"
        );
    }

    #[test]
    fn an_opencode_fork_without_a_source_launches_fresh_and_unbound() {
        let repo = tempfile::tempdir().unwrap();
        let worktree = repo.path().join("x");
        let ask = "orient. Run `clank as tester` to bind this forked session.";
        let spec = crate::cli::fork::ForkSpec {
            fork_request: None,
            grok: None,
            tool: Tool::OpenCode,
            from_session: None,
            prompt: ask.into(),
        };
        let desc = desc_with(Tool::OpenCode, None);
        let c = unbound_launch(&worktree, "tester", &desc, Some(&spec), false).unwrap();
        assert_eq!(
            c.args,
            ["--prompt".to_string(), format!("x · tester — {ask}")]
        );
        assert_eq!(binding(&worktree, "tester"), None);
    }

    fn opencode_fork_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("x");
        std::fs::create_dir(&repo).unwrap();
        let repo = repo.canonicalize().unwrap();
        crate::cli::fork::save_fork_spec(
            &repo,
            &lbl("tester"),
            &crate::cli::opencode_fork::tests::opencode_spec(),
        )
        .unwrap();
        (dir, repo)
    }

    fn opencode_profile(args: &[&str]) -> AgentDescription {
        desc_with(
            Tool::OpenCode,
            Some(LaunchConfig {
                command: Some("oc-2".into()),
                args: args.iter().map(|a| a.to_string()).collect(),
                env: BTreeMap::from([
                    ("K".to_string(), "V".to_string()),
                    (
                        crate::cli::opencode_launch::CONFIG_CONTENT.to_string(),
                        PROFILE_CONFIG.to_string(),
                    ),
                ]),
                ..Default::default()
            }),
        )
    }

    #[test]
    fn a_prepared_opencode_fork_launches_its_bound_child_under_the_profile() {
        use crate::cli::opencode_fork::tests::{CHILD, Fake};
        let (_d, repo) = opencode_fork_repo();
        let spec = crate::cli::fork::load_fork_spec(&repo, &lbl("tester"))
            .unwrap()
            .unwrap();
        let api = Fake::opencode();
        let desc = opencode_profile(&["--model", "m"]);
        let c = compose_prepared_opencode(&repo, &lbl("tester"), &desc, None, &spec, &api).unwrap();
        assert_eq!(c.program, "oc-2");
        assert_eq!(
            c.args,
            [
                "--model",
                "m",
                "--session",
                CHILD,
                "--prompt",
                "x · tester — orient"
            ]
        );
        assert_eq!(
            binding(&repo, "tester").map(|s| s.id.as_str().to_string()),
            Some(CHILD.into())
        );
        assert_kept_loaded(&c.env_overrides, "the fork's pane");
        let calls = api.calls.lock().unwrap();
        assert_eq!(calls.len(), 5);
        for call in calls.iter() {
            assert_eq!(call.backend.program, "oc-2", "{}", call.method);
            assert_eq!(call.backend.cwd, repo, "{}", call.method);
            let mut env = call.backend.env.clone();
            assert_kept_loaded(&env, &call.method);
            env.remove(crate::cli::opencode_launch::CONFIG_CONTENT);
            assert_eq!(
                env,
                BTreeMap::from([
                    ("K".to_string(), "V".to_string()),
                    (
                        "OPENCODE_DISABLE_CLAUDE_CODE_SKILLS".to_string(),
                        "1".to_string()
                    ),
                ]),
                "{}",
                call.method
            );
        }
    }

    /// A profile that selects OpenCode's server prepares its fork through
    /// that server and launches the child on it: every `opencode api` call
    /// the real composer runs, and the launch itself, carry the profile's
    /// server args and environment.
    #[test]
    fn an_opencode_fork_prepares_and_launches_on_the_profiles_server() {
        use crate::cli::opencode_fork::tests::{CHILD, opencode_spec};
        use std::os::unix::fs::PermissionsExt;
        for server in [
            &["--standalone"][..],
            &["--server", "http://h:1"],
            &["--server=http://h:1"],
        ] {
            let bin = tempfile::tempdir().unwrap();
            let program = bin.path().join("opencode");
            std::fs::write(
                &program,
                format!(
                    "#!/bin/sh\n\
                     method=\n\
                     for a in \"$@\"; do case \"$a\" in session.*) method=\"$a\";; esac; done\n\
                     {{ printf '%s\\n' \"$@\"; printf 'config %s\\n' \"$OPENCODE_CONFIG_CONTENT\"; \
                     printf 'env %s %s\\n----\\n' \"$PROFILE_MARK\" \
                     \"$OPENCODE_DISABLE_CLAUDE_CODE_SKILLS\"; }} >> \"$0.log\"\n\
                     case \"$method\" in\n\
                     session.fork) printf '{{\"data\":{{\"id\":\"{CHILD}\"}}}}' ;;\n\
                     session.get) printf '{{\"data\":{{\"id\":\"{CHILD}\",\"location\":\
                     {{\"directory\":\"%s\"}}}}}}' \"$(pwd -P)\" ;;\n\
                     esac\n"
                ),
            )
            .unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().canonicalize().unwrap();
            let label = lbl("tester");
            let spec = opencode_spec();
            crate::cli::fork::save_fork_spec(&repo, &label, &spec).unwrap();
            let server: Vec<String> = server.iter().map(|a| a.to_string()).collect();
            let desc = AgentDescription {
                tool: Tool::OpenCode,
                launch: Some(LaunchConfig {
                    command: Some(program.to_string_lossy().into_owned()),
                    args: ["--model".to_string(), "m".to_string()]
                        .into_iter()
                        .chain(server.iter().cloned())
                        .collect(),
                    env: [
                        ("PROFILE_MARK".to_string(), "p".to_string()),
                        (
                            crate::cli::opencode_launch::CONFIG_CONTENT.to_string(),
                            PROFILE_CONFIG.to_string(),
                        ),
                    ]
                    .into(),
                    ..Default::default()
                }),
                initial_prompt: None,
            };

            let composed = compose_prepared_opencode(
                &repo,
                &label,
                &desc,
                None,
                &spec,
                &crate::cli::opencode_fork::Cli,
            )
            .unwrap_or_else(|e| panic!("{server:?}: {e:#}"));

            let log = std::fs::read_to_string(bin.path().join("opencode.log")).unwrap();
            let calls: Vec<Vec<&str>> = log
                .split_terminator("----\n")
                .map(|c| c.lines().collect())
                .collect();
            let methods: Vec<&str> = calls.iter().map(|c| c[1 + server.len()]).collect();
            let announced: &[&str] = if server[0] == "--standalone" {
                &[]
            } else {
                &["session.get", "session.update"]
            };
            assert_eq!(
                methods,
                [
                    &["session.fork", "session.move", "session.get"][..],
                    announced
                ]
                .concat(),
                "{server:?}"
            );
            for call in &calls {
                assert_eq!(call[0], "api", "{server:?}: {call:?}");
                assert_eq!(&call[1..=server.len()], server.as_slice(), "{call:?}");
                assert_eq!(*call.last().unwrap(), "env p 1", "{server:?}: {call:?}");
                let config = call[call.len() - 2]
                    .strip_prefix("config ")
                    .unwrap_or_else(|| panic!("{call:?}"));
                assert_kept_loaded(
                    &BTreeMap::from([(
                        crate::cli::opencode_launch::CONFIG_CONTENT.to_string(),
                        config.to_string(),
                    )]),
                    &format!("{server:?}: {call:?}"),
                );
            }
            assert!(
                composed
                    .args
                    .windows(server.len())
                    .any(|w| w == server.as_slice()),
                "{server:?}: {:?}",
                composed.args
            );
            assert_eq!(
                composed
                    .env_overrides
                    .get("PROFILE_MARK")
                    .map(String::as_str),
                Some("p")
            );
            assert_eq!(
                crate::agent_store::binding(&repo, &label)
                    .unwrap()
                    .map(|s| s.id.as_str().to_string())
                    .as_deref(),
                Some(CHILD)
            );
        }
    }

    #[tokio::test]
    async fn a_child_whose_launch_never_ran_resumes_with_its_orientation_until_consumed() {
        use crate::cli::opencode_fork::tests::{CHILD, Fake, opencode_spec};
        let repo = tempfile::tempdir().unwrap();
        crate::git_plumbing::init_repo(repo.path()).unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "browser2": { "tool": "opencode", "role": "standby" }
            } }"#,
        );
        let label = lbl("browser2");
        let spec = opencode_spec();
        crate::cli::fork::save_fork_spec(repo.path(), &label, &spec).unwrap();
        let desc = desc_with(Tool::OpenCode, None);
        let first =
            compose_prepared_opencode(repo.path(), &label, &desc, None, &spec, &Fake::opencode())
                .unwrap();

        let retry = next_start(repo.path(), Purpose::Start).await;
        assert_eq!(session_arg(&retry), Some(CHILD), "{retry:?}");
        assert_eq!(retry.args.last(), first.args.last(), "{retry:?}");
        assert!(retry.args.last().unwrap().ends_with("orient"), "{retry:?}");

        crate::cli::fork::take_fork_spec(repo.path(), &label).unwrap();
        let later = next_start(repo.path(), Purpose::Start).await;
        assert_eq!(session_arg(&later), Some(CHILD), "{later:?}");
        assert!(
            !later.args.iter().any(|a| a.contains("orient")),
            "{later:?}"
        );
    }

    #[tokio::test]
    async fn an_opencode_fork_preview_makes_no_call_and_no_write() {
        let repo = tempfile::tempdir().unwrap();
        crate::git_plumbing::init_repo(repo.path()).unwrap();
        seed_repo_config(
            repo.path(),
            r#"{ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "browser2": { "tool": "opencode", "role": "standby" }
            } }"#,
        );
        crate::cli::fork::save_fork_spec(
            repo.path(),
            &lbl("browser2"),
            &crate::cli::opencode_fork::tests::opencode_spec(),
        )
        .unwrap();
        let before = snapshot(repo.path());
        let preview = next_start(repo.path(), Purpose::Preview).await;
        assert_eq!(preview.program, "clank", "{preview:?}");
        assert_eq!(snapshot(repo.path()), before);
    }

    #[test]
    fn opencode_launches_disable_the_claude_compat_skill_scan() {
        // The claude-flavored role skills teach background-wait
        // arming — wrong for a plugin-driven tool — and WIN
        // opencode's name dedupe over the native copies setup
        // installs (observed live). Every opencode launch mode
        // disables the compat scan; a deliberate launch.env override
        // wins.
        let desc = desc_with(Tool::OpenCode, None);
        let c =
            compose_bootstrap_launch(Path::new("/repo"), &label("kimi"), &desc).expect("compose");
        assert_eq!(
            c.env_overrides.get("OPENCODE_DISABLE_CLAUDE_CODE_SKILLS"),
            Some(&"1".to_string())
        );
        let mut env = std::collections::BTreeMap::new();
        env.insert(
            "OPENCODE_DISABLE_CLAUDE_CODE_SKILLS".to_string(),
            "0".to_string(),
        );
        let desc = desc_with(
            Tool::OpenCode,
            Some(LaunchConfig {
                command: None,
                args: vec![],
                env,
                ..Default::default()
            }),
        );
        let c =
            compose_bootstrap_launch(Path::new("/repo"), &label("kimi"), &desc).expect("compose");
        assert_eq!(
            c.env_overrides.get("OPENCODE_DISABLE_CLAUDE_CODE_SKILLS"),
            Some(&"0".to_string())
        );
        for tool in [Tool::Claude, Tool::Codex, Tool::Grok] {
            let c = compose_bootstrap_launch(
                Path::new("/repo"),
                &label("phantom"),
                &desc_with(tool, None),
            )
            .expect("compose");
            assert!(
                !c.env_overrides
                    .contains_key("OPENCODE_DISABLE_CLAUDE_CODE_SKILLS"),
                "{tool:?}"
            );
        }
    }

    /// Hosts the launch cases in a fresh process of this test binary,
    /// whose environment the parent sets and whose exec cannot take the
    /// test runner with it.
    #[test]
    fn launch_case_host() {
        if !crate::proc_run::tests::is_child() {
            return;
        }
        let said = match std::env::var("CLANK_LAUNCH_CASE").unwrap().as_str() {
            "env" => {
                let c = ComposedLaunch {
                    program: "/usr/bin/env".into(),
                    args: Vec::new(),
                    env_overrides: [("CLANK_AGENT".to_string(), "intended".to_string())]
                        .into_iter()
                        .collect(),
                    env_unset: Default::default(),
                };
                let out = crate::proc_run::run_blocking(
                    launch_spec(&c, None).stdout(crate::proc_run::Out::Capture { cap: 1 << 20 }),
                    std::time::Duration::from_secs(20),
                )
                .unwrap();
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .collect::<Vec<_>>()
                    .join("|")
            }
            "exec" => {
                let repo = tempfile::tempdir().unwrap();
                let name = label("kimi");
                let spec = crate::cli::fork::ForkSpec {
                    grok: None,
                    tool: Tool::OpenCode,
                    from_session: Some("ses_039d60658ffe0RPgue3noZ0Qqf".into()),
                    prompt: "Review the parallel fork plan.".into(),
                    fork_request: None,
                };
                crate::cli::fork::save_fork_spec(repo.path(), &name, &spec).unwrap();
                let failed = launch_consuming_fork(repo.path(), &name, true, || {
                    exec_composed(
                        ComposedLaunch {
                            program: "/nonexistent/clank-launch-fixture".into(),
                            args: Vec::new(),
                            env_overrides: Default::default(),
                            env_unset: Default::default(),
                        },
                        None,
                    )
                });
                let kept = crate::cli::fork::take_fork_spec(repo.path(), &name).unwrap();
                format!(
                    "failed={} kept={}",
                    failed.is_err(),
                    kept.is_some_and(|k| k.prompt == spec.prompt)
                )
            }
            other => panic!("no case {other}"),
        };
        println!("RESULT:{said}");
    }

    /// A real launch, from a process that inherited other agents'
    /// identities: none of them reach the program, and the identity the
    /// launch sets does.
    #[test]
    fn a_launch_carries_its_own_identity_and_no_inherited_one() {
        let mut env: Vec<(&str, &str)> = crate::agent_env::SESSION_IDENTITY_VARS
            .iter()
            .map(|var| (*var, "inherited-foreign"))
            .collect();
        env.push(("CLANK_LAUNCH_CASE", "env"));
        let said = crate::proc_run::tests::in_child("cli::agent::tests::launch_case_host", &env);
        let vars: Vec<&str> = said.split('|').collect();
        assert!(vars.contains(&"CLANK_AGENT=intended"), "{said}");
        assert!(
            !vars.iter().any(|v| v.ends_with("=inherited-foreign")),
            "an inherited identity reached the launch: {said}"
        );
    }

    /// The real exec, of a program that does not exist: it returns its
    /// error, and the fork intent it consumed is put back.
    #[test]
    fn a_failed_exec_restores_the_consumed_fork_intent() {
        let said = crate::proc_run::tests::in_child(
            "cli::agent::tests::launch_case_host",
            &[("CLANK_LAUNCH_CASE", "exec")],
        );
        assert_eq!(said, "failed=true kept=true");
    }

    fn desc_with(tool: Tool, launch: Option<LaunchConfig>) -> AgentDescription {
        AgentDescription {
            tool,
            launch,
            initial_prompt: None,
        }
    }

    #[test]
    fn bootstrap_uses_tool_from_description() {
        let desc = desc_with(
            Tool::Claude,
            Some(LaunchConfig {
                command: None,
                args: vec!["--skill".into(), "ruthless".into()],
                env: Default::default(),
                ..Default::default()
            }),
        );
        let composed = compose_bootstrap_launch(Path::new("/repo"), &label("phantom"), &desc)
            .expect("compose");
        assert_eq!(composed.program, "claude");
        assert_eq!(
            composed.args,
            vec![
                "--skill".to_string(),
                "ruthless".to_string(),
                // claude takes the name outright, so its prompt is
                // left alone.
                "-n".to_string(),
                "repo · phantom".to_string(),
                // The session binds itself from the env; the prompt
                // only opens the first turn so the Stop hook parks.
                "Session started.".to_string(),
            ]
        );
        assert_eq!(
            composed
                .env_overrides
                .get("CLANK_AGENT")
                .map(String::as_str),
            Some("phantom"),
            "the label the SessionStart hook binds from"
        );
    }

    #[test]
    fn bootstrap_prefers_launch_command_over_tool() {
        let desc = desc_with(
            Tool::Claude,
            Some(LaunchConfig {
                command: Some("my-claude-wrapper".into()),
                args: vec![],
                env: Default::default(),
                ..Default::default()
            }),
        );
        let composed = compose_bootstrap_launch(Path::new("/repo"), &label("phantom"), &desc)
            .expect("compose");
        // launch.command wins; tool=claude is only the fallback.
        assert_eq!(composed.program, "my-claude-wrapper");
    }

    #[test]
    fn bootstrap_falls_back_to_tool_when_no_launch_command() {
        // No launch profile at all → program is the tool name.
        let desc = desc_with(Tool::Codex, None);
        let composed = compose_bootstrap_launch(Path::new("/repo"), &label("phantom"), &desc)
            .expect("compose");
        assert_eq!(composed.program, "codex");
        assert_eq!(
            composed.args,
            // No name flag for this tool, so the title is DERIVED
            // from the opening message and the name has to lead it.
            vec![
                "--no-daemon".to_string(),
                "repo · phantom — Session started.".to_string()
            ]
        );
    }

    /// A fresh agy launch: the workspace trusted for this session only, and
    /// the bootstrap prompt behind agy's interactive-prompt flag, whose turn
    /// runs the SessionStart that binds it.
    #[test]
    fn a_fresh_agy_launch_trusts_its_repo_and_opens_a_turn() {
        let desc = desc_with(Tool::Agy, None);
        let composed = compose_bootstrap_launch(Path::new("/repo"), &label("sky"), &desc).unwrap();
        assert_eq!(composed.program, "agy");
        assert_eq!(
            composed.args,
            [
                "--settings",
                r#"{"trustedWorkspaces":["/repo"]}"#,
                "-i",
                "repo · sky — Session started."
            ]
        );
        assert_eq!(
            composed
                .env_overrides
                .get("CLANK_AGENT")
                .map(String::as_str),
            Some("sky")
        );
    }

    /// A bound agy agent resumes its own conversation by id, with the turn
    /// whose Stop asks it to arm its wait: a resumed conversation runs no
    /// SessionStart.
    #[test]
    fn a_bound_agy_agent_resumes_its_conversation() {
        let session = Session {
            id: clank_core::ids::SessionId::parse("f9b52fea-2467-4537-8ab7-7397295b4980").unwrap(),
            tool: Tool::Agy,
            updated_at: String::new(),
            transcript: None,
        };
        let prompt = resolve_initial_prompt(None, AutoMode::On, Tool::Agy).unwrap();
        let composed = compose_launch(
            Path::new("/repo"),
            &label("sky"),
            &session,
            None,
            Some(&prompt),
        );
        assert_eq!(
            composed.args,
            [
                "--conversation",
                "f9b52fea-2467-4537-8ab7-7397295b4980",
                "--settings",
                r#"{"trustedWorkspaces":["/repo"]}"#,
                "-i",
                &format!("repo · sky — {DEFAULT_AUTO_PROMPT_AGY}"),
            ]
        );
    }

    /// Pinned: exact equality so a future wording tweak fails the
    /// test deliberately. The tools with a clank SessionStart hook
    /// bind themselves and are only asked to open a turn; the rest are
    /// still asked to bind.
    #[test]
    fn bootstrap_prompt_is_pinned_per_tool() {
        let l = label("phantom");
        for tool in [Tool::Claude, Tool::Codex, Tool::OpenCode, Tool::Agy] {
            assert_eq!(bootstrap_prompt(tool, &l), "Session started.", "{tool:?}");
        }
        assert_eq!(
            bootstrap_prompt(Tool::Grok, &l),
            "Run `clank as phantom` to bind this session.",
        );
    }

    /// Every composed launch — bootstrap, resume, attach, fork — runs
    /// the tool with the label it IS, after the scrub of whatever the
    /// launching shell carried, and nothing in the profile can
    /// override it.
    #[test]
    fn every_launch_carries_its_own_label_for_the_hooks() {
        let launch = LaunchConfig {
            command: None,
            args: vec![],
            env: [("CLANK_AGENT".to_string(), "impostor".to_string())]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let desc = desc_with(Tool::Claude, Some(launch.clone()));
        let boot = compose_bootstrap_launch(Path::new("/repo"), &label("real"), &desc).unwrap();
        assert_eq!(
            boot.env_overrides.get("CLANK_AGENT").map(String::as_str),
            Some("real")
        );
        let attach = compose_attach_launch(Tool::Claude, &label("real"), Some(&launch), "1f47");
        assert_eq!(
            attach.env_overrides.get("CLANK_AGENT").map(String::as_str),
            Some("real")
        );
        let session = Session {
            id: clank_core::ids::SessionId::parse("9c96eb03-1458-4bac-abbb-90243cfd422c").unwrap(),
            tool: Tool::Claude,
            updated_at: String::new(),
            transcript: None,
        };
        let resume = compose_launch(
            Path::new("/repo"),
            &label("real"),
            &session,
            Some(&launch),
            None,
        );
        assert_eq!(
            resume.env_overrides.get("CLANK_AGENT").map(String::as_str),
            Some("real")
        );
    }

    #[test]
    fn resolve_initial_prompt_empty_declaration_string_disables_prompt_under_auto_off() {
        // Declaration is authoritative regardless of auto_mode.
        let out = resolve_initial_prompt(Some(""), AutoMode::Off, Tool::Claude);
        assert_eq!(out, None);
    }

    #[test]
    fn agent_row_bound_uses_session_tool() {
        let session = make_session();
        let row = AgentRow::from_join(
            &label("alice"),
            "reviewer",
            "commit",
            Tool::Codex, // description tool (overridden by session when bound)
            Some(&session),
        );
        assert_eq!(row.label, "alice");
        assert_eq!(row.role, "reviewer");
        assert_eq!(row.review, "commit");
        assert!(row.bound);
        assert_eq!(row.tool.as_deref(), Some("claude")); // from session
        assert!(row.session_id.is_some());
    }

    #[test]
    fn agent_row_unbound_uses_description_tool() {
        let row = AgentRow::from_join(&label("alice"), "reviewer", "gate", Tool::Claude, None);
        assert!(!row.bound);
        assert_eq!(row.review, "gate");
        assert_eq!(row.tool.as_deref(), Some("claude"));
        assert!(row.session_id.is_none());
    }

    #[test]
    fn agent_row_master_has_no_review_tier() {
        let row = AgentRow::from_join(&label("boss"), "master", "—", Tool::Claude, None);
        assert_eq!(row.role, "master");
        assert_eq!(row.review, "—");
    }

    #[test]
    fn codex_trust_appends_preserves_and_never_overrides() {
        // codex-trust-at-launch: the ensure step mirrors codex's own
        // Yes-answer write, appends without touching existing content,
        // and NEVER rewrites an existing projects entry (a prior user
        // decision — possibly an explicit distrust).
        let home = tempfile::tempdir().unwrap();
        let cfg = home.path().join(".codex/config.toml");
        let root_a = std::path::Path::new("/repos/alpha");
        let root_b = std::path::Path::new("/repos/beta");

        // Creates the file when absent.
        ensure_codex_project_trust(&home.path().join(".codex"), root_a).unwrap();
        let body = std::fs::read_to_string(&cfg).unwrap();
        assert!(body.contains("[projects.\"/repos/alpha\"]"));
        assert!(body.contains("trust_level = \"trusted\""));

        // Idempotent: a second ensure adds nothing.
        ensure_codex_project_trust(&home.path().join(".codex"), root_a).unwrap();
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), body);

        // Existing content (including an explicit DISTRUST for beta)
        // survives verbatim; beta's entry is never overridden.
        let seeded =
            "model = \"gpt-5.5\"\n\n[projects.\"/repos/beta\"]\ntrust_level = \"untrusted\"\n"
                .to_string();
        std::fs::write(&cfg, &seeded).unwrap();
        ensure_codex_project_trust(&home.path().join(".codex"), root_b).unwrap();
        assert_eq!(
            std::fs::read_to_string(&cfg).unwrap(),
            seeded,
            "an existing entry is a prior user decision — untouched"
        );
        ensure_codex_project_trust(&home.path().join(".codex"), root_a).unwrap();
        let body = std::fs::read_to_string(&cfg).unwrap();
        assert!(
            body.starts_with(&seeded),
            "existing file preserved verbatim"
        );
        assert!(body.contains("[projects.\"/repos/alpha\"]\ntrust_level = \"trusted\""));
    }

    #[test]
    fn simultaneous_codex_trust_updates_preserve_each_project() {
        let home = tempfile::tempdir().unwrap();
        let profile = home.path().join("profile");
        std::thread::scope(|scope| {
            for n in 0..8 {
                let profile = &profile;
                scope.spawn(move || {
                    ensure_codex_project_trust(profile, Path::new(&format!("/repos/project-{n}")))
                        .unwrap()
                });
            }
        });
        let config = std::fs::read_to_string(profile.join("config.toml")).unwrap();
        for n in 0..8 {
            assert_eq!(
                config
                    .matches(&format!("[projects.\"/repos/project-{n}\"]"))
                    .count(),
                1
            );
        }
        assert!(!home.path().join(".codex").exists());
    }

    #[test]
    fn grok_bootstrap_launch_carries_trust_before_the_bind_prompt() {
        // codex 703312b: a registered grok agent with NO bound session
        // and no fork spec reaches compose_bootstrap_launch — the trust
        // flag must ride that path too or the first `clank agent start`
        // hits grok's folder-trust prompt.
        let desc = AgentDescription {
            tool: Tool::Grok,
            launch: None,
            initial_prompt: None,
        };
        let c = compose_bootstrap_launch(Path::new("/repo"), &label("fresh-grok"), &desc)
            .expect("compose");
        assert_eq!(c.program, "grok");
        assert_eq!(&c.args[..3], &["--cwd", "/repo", "--trust"]);
        assert_eq!(c.args.len(), 4, "cwd + trust + bind prompt");
    }

    /// A fixture HOME in which `sid` IS resumable for `tool`, so a
    /// test can assert the resume argv without depending on the real
    /// `$HOME`. Mirrors each tool's real store layout — the probe
    /// walks these paths for real.
    fn home_with_session(tool: Tool, sid: &str) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        match tool {
            Tool::Claude => {
                let d = h.join(".claude/projects/some-project");
                std::fs::create_dir_all(&d).unwrap();
                std::fs::write(d.join(format!("{sid}.jsonl")), "{}\n").unwrap();
            }
            Tool::Codex => {
                let d = h.join(".codex/sessions/2026/08/13");
                std::fs::create_dir_all(&d).unwrap();
                std::fs::write(d.join(format!("rollout-{sid}.jsonl")), "{}\n").unwrap();
            }
            Tool::Grok => {
                std::fs::create_dir_all(h.join(".grok/sessions/cwd-group").join(sid)).unwrap();
            }
            Tool::OpenCode => {}
            Tool::Agy => {
                let d = h.join(".gemini/antigravity-cli/conversations");
                std::fs::create_dir_all(&d).unwrap();
                std::fs::write(d.join(format!("{sid}.db")), "").unwrap();
            }
        }
        home
    }

    /// A forked Claude agent whose profile names its own
    /// CLAUDE_CONFIG_DIR is re-probed there at launch: its session there is
    /// forked, and one only under HOME/.claude is not its own.
    #[test]
    fn a_claude_fork_is_reprobed_in_its_profiles_config_dir() {
        let sid = "cccccccc-1111-2222-3333-444444444444";
        for in_custom in [true, false] {
            let home = tempfile::tempdir().unwrap();
            let custom = home.path().join("custom-claude");
            let projects = match in_custom {
                true => custom.join("projects/p"),
                false => home.path().join(".claude/projects/p"),
            };
            std::fs::create_dir_all(&projects).unwrap();
            std::fs::write(projects.join(format!("{sid}.jsonl")), "{}\n").unwrap();
            let desc = AgentDescription {
                tool: Tool::Claude,
                launch: Some(LaunchConfig {
                    env: [(
                        "CLAUDE_CONFIG_DIR".to_string(),
                        custom.to_string_lossy().into_owned(),
                    )]
                    .into(),
                    ..LaunchConfig::default()
                }),
                initial_prompt: None,
            };
            let spec = crate::cli::fork::ForkSpec {
                fork_request: None,
                grok: None,
                tool: Tool::Claude,
                from_session: Some(sid.into()),
                prompt: "orient".into(),
            };
            let c = compose_fork_launch(
                &lbl("tester"),
                &spec,
                &desc,
                std::path::Path::new("/repo/.clank/worktrees/x"),
                &crate::agent_env::StoreCaller::Home(Some(home.path())),
            );
            assert_eq!(c.args.iter().any(|a| a == sid), in_custom, "{:?}", c.args);
        }
    }

    #[test]
    fn grok_fork_preview_uses_preparation_owner() {
        let desc = AgentDescription {
            tool: Tool::Grok,
            launch: None,
            initial_prompt: None,
        };
        let wt = std::path::Path::new("/repo/.clank/worktrees/x");
        let spec = crate::cli::fork::ForkSpec {
            fork_request: None,
            grok: None,
            tool: Tool::Grok,
            from_session: Some("cccccccc-1111-2222-3333-444444444444".into()),
            prompt: "orient".into(),
        };
        let home = home_with_session(Tool::Grok, "cccccccc-1111-2222-3333-444444444444");
        let c = compose_fork_launch(
            &lbl("tester"),
            &spec,
            &desc,
            wt,
            &crate::agent_env::StoreCaller::Home(Some(home.path())),
        );
        assert_eq!(c.program, "clank");
        assert_eq!(
            c.args,
            vec![
                "agent",
                "start",
                "tester",
                "--repo",
                "/repo/.clank/worktrees/x",
            ]
        );

        let spec = crate::cli::fork::ForkSpec {
            fork_request: None,
            grok: None,
            tool: Tool::Grok,
            from_session: None,
            prompt: "orient".into(),
        };
        let c = compose_fork_launch(
            &lbl("tester"),
            &spec,
            &desc,
            wt,
            &crate::agent_env::StoreCaller::Home(None),
        );
        assert_eq!(c.program, "clank");
        assert_eq!(
            c.args,
            vec![
                "agent",
                "start",
                "tester",
                "--repo",
                "/repo/.clank/worktrees/x"
            ]
        );
    }

    #[test]
    fn prepared_grok_launch_uses_child_cwd_and_identity_for_fresh_and_resume() {
        let repo = Path::new("/child");
        let id = "22222222-2222-4222-8222-222222222222";
        let desc = AgentDescription {
            tool: Tool::Grok,
            launch: Some(LaunchConfig {
                command: Some("configured-grok".into()),
                args: vec!["--model".into(), "chosen".into()],
                env: BTreeMap::from([
                    ("GROK_SESSION_ID".into(), "ancestor".into()),
                    ("CODEX_THREAD_ID".into(), "foreign".into()),
                ]),
                ..Default::default()
            }),
            initial_prompt: None,
        };
        for resume in [false, true] {
            let c = compose_prepared_grok(
                repo,
                &lbl("grok"),
                &desc,
                &super::super::grok_launch::Prepared {
                    id: id.into(),
                    resume,
                    prompt: "orient".into(),
                },
            );
            assert_eq!(c.program, "configured-grok");
            assert_eq!(
                c.args,
                vec![
                    "--model",
                    "chosen",
                    if resume { "--resume" } else { "--session-id" },
                    id,
                    "--cwd",
                    "/child",
                    "--trust",
                    "child · grok — orient"
                ]
            );
            assert_eq!(c.env_overrides.get("GROK_SESSION_ID").unwrap(), id);
            assert_eq!(c.env_overrides.get("CLANK_AGENT").unwrap(), "grok");
            assert!(!c.env_overrides.contains_key("CODEX_THREAD_ID"));
            assert!(!c.args.iter().any(|a| a == "--fork-session"));
        }
    }

    #[test]
    fn fork_launch_without_source_session_bootstraps_with_orientation() {
        // fork-robustness: a spec with no from_session launches a FRESH
        // session that still carries the orientation prompt — no
        // --resume/fork argv, same shape as the bootstrap launch.
        let desc = AgentDescription {
            tool: Tool::Claude,
            launch: None,
            initial_prompt: None,
        };
        let spec = crate::cli::fork::ForkSpec {
            fork_request: None,
            grok: None,
            tool: Tool::Claude,
            from_session: None,
            prompt: "You are `claude` in worktree `x`…".into(),
        };
        let wt = std::path::Path::new("/repo/.clank/worktrees/x");
        let c = compose_fork_launch(
            &lbl("tester"),
            &spec,
            &desc,
            wt,
            &crate::agent_env::StoreCaller::Home(None),
        );
        assert_eq!(c.program, "claude");
        assert_eq!(
            c.args,
            vec!["-n", "x · tester", "You are `claude` in worktree `x`…"]
        );

        let spec = crate::cli::fork::ForkSpec {
            fork_request: None,
            grok: None,
            tool: Tool::Codex,
            from_session: None,
            prompt: "orient".into(),
        };
        let desc = AgentDescription {
            tool: Tool::Codex,
            launch: None,
            initial_prompt: None,
        };
        let c = compose_fork_launch(
            &lbl("tester"),
            &spec,
            &desc,
            wt,
            &crate::agent_env::StoreCaller::Home(None),
        );
        assert_eq!(c.program, "codex");
        assert_eq!(
            c.args,
            vec!["--no-daemon", "x · tester — orient"],
            "no fork/-C argv without a source session"
        );
    }

    #[test]
    fn fork_launch_falls_back_fresh_when_the_transcript_vanished() {
        // Boundary TWO: the seed was validated when the fork was
        // built, but the transcript can be deleted before the pane
        // launches. `--resume` on a dead id exits immediately with no
        // pane and no error, so the fork's gate would wait forever on
        // a reviewer that never started.
        let wt = std::path::Path::new("/repo/.clank/worktrees/x");
        let empty = tempfile::tempdir().unwrap();
        for tool in [Tool::Claude, Tool::Codex] {
            let desc = AgentDescription {
                tool,
                launch: None,
                initial_prompt: None,
            };
            let spec = crate::cli::fork::ForkSpec {
                fork_request: None,
                grok: None,
                tool,
                from_session: Some("gone-999".into()),
                prompt: "orient".into(),
            };
            let c = compose_fork_launch(
                &lbl("tester"),
                &spec,
                &desc,
                wt,
                &crate::agent_env::StoreCaller::Home(Some(empty.path())),
            );
            assert!(
                !c.args.iter().any(|a| a == "--resume" || a == "fork"),
                "{tool:?} must not resume a transcript that is gone: {:?}",
                c.args
            );
            // Still carries the orientation prompt — now behind the
            // session name for the tools whose title is derived.
            assert!(
                c.args.iter().any(|a| a.ends_with("orient")),
                "{tool:?} fresh launch still carries the orientation prompt: {:?}",
                c.args
            );
        }
    }

    #[test]
    fn fork_launch_still_prepares_when_the_store_cannot_be_probed() {
        // opencode's store is unprobeable, so the probe answers None
        // — "cannot tell", never "gone". Treating it as gone would
        // silently discard LIVE sessions, which is a worse bug than
        // the one being fixed.
        let desc = AgentDescription {
            tool: Tool::OpenCode,
            launch: None,
            initial_prompt: None,
        };
        let spec = crate::cli::fork::ForkSpec {
            fork_request: None,
            grok: None,
            tool: Tool::OpenCode,
            from_session: Some("ses_0af1b2c3d4e5f607".into()),
            prompt: "orient".into(),
        };
        let empty = tempfile::tempdir().unwrap();
        let c = compose_fork_launch(
            &lbl("tester"),
            &spec,
            &desc,
            std::path::Path::new("/repo/.clank/worktrees/x"),
            &crate::agent_env::StoreCaller::Home(Some(empty.path())),
        );
        assert_eq!(
            c.args,
            [
                "agent",
                "start",
                "tester",
                "--repo",
                "/repo/.clank/worktrees/x"
            ],
            "unprobeable must still be prepared from its source"
        );
    }

    /// The launch's re-probe finds a session whose rollout codex has
    /// compressed, and forks it; with no rollout at all it starts fresh.
    #[test]
    fn a_compressed_codex_rollout_survives_the_fork_launch_reprobe() {
        let sid = "019fd9e3-9263-74c1-866e-177b1ddf4a66";
        let desc = AgentDescription {
            tool: Tool::Codex,
            launch: None,
            initial_prompt: None,
        };
        let spec = crate::cli::fork::ForkSpec {
            fork_request: None,
            grok: None,
            tool: Tool::Codex,
            from_session: Some(sid.into()),
            prompt: "orient".into(),
        };
        let home = tempfile::tempdir().unwrap();
        let launch = || {
            compose_fork_launch(
                &lbl("tester"),
                &spec,
                &desc,
                std::path::Path::new("/repo/.clank/worktrees/x"),
                &crate::agent_env::StoreCaller::Home(Some(home.path())),
            )
        };
        assert!(!launch().args.iter().any(|a| a == sid), "absent: fresh");
        let day = home.path().join(".codex/sessions/2026/08/07");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join(format!("rollout-2026-08-07T11-43-17-{sid}.jsonl.zst")),
            b"",
        )
        .unwrap();
        let c = launch();
        assert_eq!(
            &c.args[..5],
            ["--no-daemon", "fork", "-C", "/repo/.clank/worktrees/x", sid]
        );
    }

    /// A codex fork is re-probed in its profile's CODEX_HOME, absolute or
    /// under the worktree: forked from a session there, started fresh
    /// from one only under HOME/.codex.
    #[test]
    fn a_codex_fork_is_reprobed_in_its_profiles_codex_home() {
        let sid = "019fd9e3-9263-74c1-866e-177b1ddf4a66";
        for relative in [false, true] {
            let home = home_with_session(Tool::Codex, sid);
            let worktree = tempfile::tempdir().unwrap();
            let absolute = home.path().join("codex-profile");
            let (value, store) = match relative {
                true => ("rel".to_string(), worktree.path().join("rel")),
                false => (absolute.to_string_lossy().into_owned(), absolute.clone()),
            };
            let desc = AgentDescription {
                tool: Tool::Codex,
                launch: Some(LaunchConfig {
                    env: [("CODEX_HOME".to_string(), value)].into(),
                    ..Default::default()
                }),
                initial_prompt: None,
            };
            let spec = crate::cli::fork::ForkSpec {
                fork_request: None,
                grok: None,
                tool: Tool::Codex,
                from_session: Some(sid.into()),
                prompt: "orient".into(),
            };
            let forks = || {
                compose_fork_launch(
                    &lbl("tester"),
                    &spec,
                    &desc,
                    worktree.path(),
                    &crate::agent_env::StoreCaller::Home(Some(home.path())),
                )
                .args
                .iter()
                .any(|a| a == sid)
            };
            assert!(
                !forks(),
                "only under HOME/.codex: fresh (relative: {relative})"
            );
            let day = store.join("sessions/2026/08/07");
            std::fs::create_dir_all(&day).unwrap();
            std::fs::write(day.join(format!("rollout-{sid}.jsonl")), "{}\n").unwrap();
            assert!(forks(), "under CODEX_HOME: forked (relative: {relative})");
        }
    }

    #[test]
    fn fork_launch_composes_per_tool_with_orientation_prompt() {
        // clank-fork-worktree-sessions: the seeded fork spec turns
        // into the per-tool fork argv with the orientation prompt
        // as the trailing positional. Both tools fork cleanly
        // (verified live 2026-06-10 — the stale "codex can't fork"
        // research claim is dead).
        let desc = AgentDescription {
            tool: Tool::Claude,
            launch: None,
            initial_prompt: None,
        };
        let spec = crate::cli::fork::ForkSpec {
            fork_request: None,
            grok: None,
            tool: Tool::Claude,
            from_session: Some("abc-123".into()),
            prompt: "You are `claude` in worktree `x`…".into(),
        };
        let wt = std::path::Path::new("/repo/.clank/worktrees/x");
        let home = home_with_session(Tool::Claude, "abc-123");
        let c = compose_fork_launch(
            &lbl("tester"),
            &spec,
            &desc,
            wt,
            &crate::agent_env::StoreCaller::Home(Some(home.path())),
        );
        assert_eq!(c.program, "claude");
        // claude takes cwd from the pane — no -C.
        assert_eq!(
            c.args,
            vec![
                "--resume",
                "abc-123",
                "--fork-session",
                // Named for the FORK, not the session it was copied from.
                "-n",
                "x · tester",
                "You are `claude` in worktree `x`…",
            ]
        );

        let desc = AgentDescription {
            tool: Tool::Codex,
            launch: None,
            initial_prompt: None,
        };
        let spec = crate::cli::fork::ForkSpec {
            fork_request: None,
            grok: None,
            tool: Tool::Codex,
            from_session: Some("def-456".into()),
            prompt: "orient".into(),
        };
        let codex_home = home_with_session(Tool::Codex, "def-456");
        let c = compose_fork_launch(
            &lbl("tester"),
            &spec,
            &desc,
            wt,
            &crate::agent_env::StoreCaller::Home(Some(codex_home.path())),
        );
        assert_eq!(c.program, "codex");
        // codex gets -C <worktree> so it doesn't prompt for the cwd
        // (fork-codex-cd-flag).
        assert_eq!(
            c.args,
            vec![
                "--no-daemon",
                "fork",
                "-C",
                "/repo/.clank/worktrees/x",
                "def-456",
                // codex has no name flag: the name leads the prompt.
                "x · tester — orient",
            ]
        );
    }

    const SUCCESSOR: &str = "0f3e5c2a-1b4d-4e6f-8a9b-0c1d2e3f4a5b";

    fn instant(s: &str) -> time::OffsetDateTime {
        time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).unwrap()
    }

    fn marker(at: &str) -> clank_core::agent_config::ResumePending {
        clank_core::agent_config::ResumePending { at: at.into() }
    }

    #[test]
    fn a_resume_is_forgotten_only_when_its_marker_is_old_and_nobody_holds_it() {
        let now = instant("2026-11-03T00:01:00Z");
        let pane = Holder::Pane {
            session: "s".into(),
            tab: "t".into(),
        };
        let uncertain = Holder::Uncertain {
            session: "s".into(),
            why: "w".into(),
        };
        let old = marker("2026-11-03T00:00:00Z");
        for (marker, holder, forgotten, why) in [
            (Some(&old), &Holder::Nobody, true, "60s old, nobody"),
            (
                Some(&marker("2026-11-03T00:00:01Z")),
                &Holder::Nobody,
                false,
                "younger",
            ),
            (Some(&old), &pane, false, "a live holder"),
            (Some(&old), &uncertain, false, "an uncertain holder"),
            (None, &Holder::Nobody, false, "no marker"),
        ] {
            assert_eq!(never_checked_in(marker, now, holder), forgotten, "{why}");
        }
    }

    thread_local! {
        static LAUNCHED: std::cell::RefCell<Vec<ComposedLaunch>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    fn record_launch(c: ComposedLaunch, _: Option<&Path>) -> anyhow::Result<()> {
        LAUNCHED.with(|l| l.borrow_mut().push(c));
        Ok(())
    }

    fn launched() -> Vec<ComposedLaunch> {
        LAUNCHED.with(|l| std::mem::take(&mut *l.borrow_mut()))
    }

    const GONE: &str = "ses_def0ffe86ffeKnEmiwiP1mYVmL";

    /// A codex start from outside the selected repo, whose profile names a
    /// relative HOME and CODEX_HOME: the pending fork's source, in the
    /// store under the repo, is forked, and the launch carries that store,
    /// the one every probe of the agent's sessions looks in, absolute.
    #[tokio::test]
    async fn a_codex_start_pins_the_store_its_probe_reads_whatever_the_callers_cwd() {
        let sid = "019fd9e3-9263-74c1-866e-177b1ddf4a66";
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        assert_ne!(
            std::env::current_dir().unwrap(),
            repo,
            "the caller is elsewhere"
        );
        crate::git_plumbing::init_repo(&repo).unwrap();
        seed_repo_config(
            &repo,
            r#"{ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "browser2": { "tool": "codex", "role": "standby",
                              "launch": { "env": { "HOME": "home", "CODEX_HOME": "rel" } } }
            } }"#,
        );
        let label = AgentLabel::parse("browser2").unwrap();
        crate::cli::fork::save_fork_spec(
            &repo,
            &label,
            &crate::cli::fork::ForkSpec {
                fork_request: None,
                tool: Tool::Codex,
                from_session: Some(sid.into()),
                prompt: "forked".into(),
                grok: None,
            },
        )
        .unwrap();
        let day = repo.join("rel/sessions/2026/08/07");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join(format!("rollout-2026-08-07T11-43-17-{sid}.jsonl")),
            "{}\n",
        )
        .unwrap();
        std::fs::create_dir_all(repo.join("home")).unwrap();

        start_with(
            AgentStartArgs {
                name: "browser2".into(),
                repo: Some(repo.clone()),
                print: false,
            },
            Purpose::Start,
            nobody_runs_it,
            &NoApiCalls,
            &NoApiCalls,
            record_launch,
        )
        .await
        .unwrap();
        let [launch] = launched().try_into().unwrap();
        assert!(
            launch.args.iter().any(|a| a == sid),
            "the fork is kept: {launch:?}"
        );
        let roster = crate::agent_store::try_resolve_via_team(&repo)
            .unwrap()
            .unwrap();
        let desc = find_in_set(&roster, &label).unwrap();
        let probed = crate::session_probe::store_root(
            &Tool::Codex,
            desc.launch.as_ref(),
            &repo,
            &crate::agent_env::Process,
        );
        assert_eq!(probed, Some(repo.join("rel")));
        let carried = |key: &str| launch.env_overrides.get(key).map(PathBuf::from);
        assert_eq!(carried("CODEX_HOME"), probed, "{launch:?}");
        assert_eq!(carried("HOME"), Some(repo.join("home")), "{launch:?}");
        assert!(
            repo.join("rel/hooks.json").exists(),
            "setup is repaired in that store"
        );
        assert!(
            repo.join("rel/config.toml").exists(),
            "trust is recorded in that store"
        );
    }

    /// A git repo whose `browser2` is a standalone OpenCode agent bound to
    /// `GONE`, with its home and config in the tempdir: a real start there
    /// runs everything but the exec.
    fn opencode_agent_bound_to_gone() -> tempfile::TempDir {
        opencode_agent_bound_to_gone_with(&["--standalone"])
    }

    fn opencode_agent_bound_to_gone_with(args: &[&str]) -> tempfile::TempDir {
        let repo = opencode_agent(args, None);
        let gone = SessionId::parse(GONE).unwrap();
        crate::agent_store::bind_session_to_agent(repo.path(), &browser2(), Tool::OpenCode, &gone)
            .unwrap();
        repo
    }

    /// A git repo whose unbound `browser2` is an OpenCode agent launched
    /// with `args` and, if any, the profile's `config` content.
    fn opencode_agent(args: &[&str], config: Option<&str>) -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        crate::git_plumbing::init_repo(repo.path()).unwrap();
        let mut launch = serde_json::json!({
            "args": args,
            "env": {
                "HOME": repo.path().join("home"),
                "XDG_CONFIG_HOME": repo.path().join("config"),
            },
        });
        if let Some(config) = config {
            launch["env"][crate::cli::opencode_launch::CONFIG_CONTENT] = config.into();
        }
        seed_repo_config(
            repo.path(),
            &serde_json::json!({ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "browser2": { "tool": "opencode", "role": "standby", "launch": launch },
            } })
            .to_string(),
        );
        repo
    }

    async fn start_opencode_browser2(
        repo: &Path,
        print: bool,
        opencode: &dyn crate::cli::opencode_fork::Api,
    ) -> Option<ComposedLaunch> {
        start_with(
            AgentStartArgs {
                name: "browser2".into(),
                repo: Some(repo.to_path_buf()),
                print,
            },
            Purpose::Start,
            nobody_runs_it,
            opencode,
            &NoApiCalls,
            record_launch,
        )
        .await
        .unwrap()
    }

    /// A git repo whose unbound `browser2` is an agy agent with a launch
    /// profile, holding a fork intent of `agy_fork::tests::SOURCE`.
    fn agy_fork_agent() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        crate::git_plumbing::init_repo(&repo).unwrap();
        seed_repo_config(
            &repo,
            &serde_json::json!({ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "browser2": { "tool": "agy", "role": "standby", "launch": {
                    "command": "agy-x",
                    "env": { "HOME": repo.join("home"), "K": "V" },
                } },
            } })
            .to_string(),
        );
        crate::cli::fork::save_fork_spec(
            &repo,
            &browser2(),
            &crate::cli::agy_fork::tests::agy_spec(),
        )
        .unwrap();
        (dir, repo)
    }

    async fn start_agy_browser2(
        repo: &Path,
        print: bool,
        agy: &dyn crate::cli::agy_fork::Acp,
        exec: Exec,
    ) -> anyhow::Result<Option<ComposedLaunch>> {
        start_with(
            AgentStartArgs {
                name: "browser2".into(),
                repo: Some(repo.to_path_buf()),
                print,
            },
            Purpose::Start,
            nobody_runs_it,
            &NoApiCalls,
            agy,
            exec,
        )
        .await
    }

    fn failed_exec(_: ComposedLaunch, _: Option<&Path>) -> anyhow::Result<()> {
        anyhow::bail!("No such file or directory")
    }

    fn conversation_arg(c: &ComposedLaunch) -> Option<&str> {
        let at = c.args.iter().position(|a| a == "--conversation")?;
        c.args.get(at + 1).map(String::as_str)
    }

    fn agy_prompt(c: &ComposedLaunch) -> Option<&str> {
        let at = c
            .args
            .iter()
            .position(|a| a == super::super::agy_launch::PROMPT_FLAG)?;
        c.args.get(at + 1).map(String::as_str)
    }

    /// The fork runs the agy the pane runs, under the same environment but
    /// the pane's identity, in the clone's repo; its child is bound and
    /// resumed with the orientation, which the launch then consumes.
    #[tokio::test]
    async fn an_agy_fork_is_made_by_the_panes_agy_and_its_child_resumed_oriented() {
        use crate::cli::agy_fork::tests::{CHILD, Fake, SOURCE};
        let (_d, repo) = agy_fork_agent();
        let acp = Fake::agy();
        assert!(
            start_agy_browser2(&repo, false, &acp, record_launch)
                .await
                .unwrap()
                .is_none()
        );
        let [launch] = &launched()[..] else {
            panic!("one launch")
        };
        let calls = acp.calls.lock().unwrap();
        let [(backend, source)] = &calls[..] else {
            panic!("one fork: {calls:?}")
        };
        assert_eq!(source, SOURCE);
        assert_eq!(backend.cwd, repo);
        assert_eq!(backend.program, "agy-x");
        assert_eq!(launch.program, backend.program);
        let mut pane_env = launch.env_overrides.clone();
        pane_env.remove(crate::agent_env::ENV_CLANK_AGENT);
        assert_eq!(backend.env, pane_env);
        assert_eq!(backend.env.get("K").map(String::as_str), Some("V"));

        assert_eq!(conversation_arg(launch), Some(CHILD), "{launch:?}");
        assert!(
            agy_prompt(launch).is_some_and(|p| p.ends_with("orient")),
            "{launch:?}"
        );
        let bound = crate::agent_store::binding(&repo, &browser2())
            .unwrap()
            .unwrap();
        assert_eq!((bound.tool, bound.id.as_str()), (Tool::Agy, CHILD));
        assert!(
            crate::cli::fork::load_fork_spec(&repo, &browser2())
                .unwrap()
                .is_none(),
            "a launch that runs owns the orientation"
        );
    }

    /// A start whose launch failed after the child was bound leaves the
    /// orientation for the next start, which resumes the child with it
    /// and forks nothing.
    #[tokio::test]
    async fn a_retry_after_a_failed_launch_resumes_the_child_with_its_orientation() {
        use crate::cli::agy_fork::tests::{CHILD, Fake};
        let (_d, repo) = agy_fork_agent();
        start_agy_browser2(&repo, false, &Fake::agy(), failed_exec)
            .await
            .unwrap_err();
        start_agy_browser2(&repo, false, &NoApiCalls, record_launch)
            .await
            .unwrap();
        let [launch] = &launched()[..] else {
            panic!("one launch")
        };
        assert_eq!(conversation_arg(launch), Some(CHILD), "{launch:?}");
        assert!(
            agy_prompt(launch).is_some_and(|p| p.ends_with("orient")),
            "{launch:?}"
        );
    }

    #[tokio::test]
    async fn an_agy_fork_preview_makes_no_call_and_no_write() {
        let (_d, repo) = agy_fork_agent();
        let before = crate::cli::fork::pending_fork(&repo, &browser2()).unwrap();
        let preview = start_agy_browser2(&repo, true, &NoApiCalls, never_launched)
            .await
            .unwrap()
            .expect("print returns the launch");
        assert_eq!(preview.program, "clank");
        assert_eq!(
            crate::cli::fork::pending_fork(&repo, &browser2()).unwrap(),
            before
        );
        assert_eq!(
            crate::agent_store::binding(&repo, &browser2()).unwrap(),
            None
        );
    }

    /// The kimi incident: bound to a session OpenCode never created, every
    /// start resumed the same missing id.
    #[tokio::test]
    async fn a_start_whose_opencode_session_is_gone_binds_one_opencode_has() {
        let repo = opencode_agent_bound_to_gone();
        let opencode = OpenCode::recorded();
        assert!(
            start_opencode_browser2(repo.path(), false, &opencode)
                .await
                .is_none()
        );
        let bound = crate::agent_store::binding(repo.path(), &browser2())
            .unwrap()
            .unwrap();
        assert_ne!(bound.id.as_str(), GONE);
        assert_eq!(bound.tool, Tool::OpenCode);
        assert!(opencode.has(bound.id.as_str()), "{bound:?}");
        let [launch] = &launched()[..] else {
            panic!("one launch")
        };
        assert_eq!(session_arg(launch), Some(bound.id.as_str()), "{launch:?}");
        assert_eq!(
            launch
                .env_overrides
                .get(crate::agent_env::ENV_CLANK_BOOTSTRAP_SESSION),
            Some(&bound.id.as_str().to_string()),
            "the plugin arms the new session's wait"
        );
        assert!(!launch.args.iter().any(|a| a == GONE), "{launch:?}");
    }

    /// A marker no plugin could arm on (its idle check failed, or it was
    /// unloaded first) stays set; resuming the agent writes it again, which
    /// is a new event for the instance loaded now.
    #[tokio::test]
    async fn a_resume_tells_a_shared_server_again_of_a_marker_still_standing() {
        let repo = opencode_agent_bound_to_gone_with(&[]);
        let standing = serde_json::json!({ "keep": 1, "clank": { "bound": "browser2" } });
        let opencode = OpenCode::recorded().holding(GONE, repo.path(), Some(standing.clone()));
        start_opencode_browser2(repo.path(), false, &opencode).await;
        let [launch] = &launched()[..] else {
            panic!("one launch")
        };
        assert_eq!(session_arg(launch), Some(GONE), "{launch:?}");
        assert_eq!(
            *opencode.markers.lock().unwrap(),
            [(GONE.to_string(), standing)]
        );

        opencode
            .metadata
            .lock()
            .unwrap()
            .insert(GONE.into(), serde_json::json!({ "keep": 1 }));
        start_opencode_browser2(repo.path(), false, &opencode).await;
        launched();
        assert_eq!(
            opencode.markers.lock().unwrap().len(),
            1,
            "a consumed marker is not written again"
        );
        start_opencode_browser2(repo.path(), true, &opencode).await;
        assert_eq!(
            opencode.markers.lock().unwrap().len(),
            1,
            "nor by a preview"
        );
    }

    #[tokio::test]
    async fn a_store_that_cannot_be_read_resumes_the_binding_as_it_is() {
        let repo = opencode_agent_bound_to_gone();
        let opencode = OpenCode::unreadable("sqlite3 is not available");
        start_opencode_browser2(repo.path(), false, &opencode).await;
        let bound = crate::agent_store::binding(repo.path(), &browser2())
            .unwrap()
            .unwrap();
        assert_eq!(bound.id.as_str(), GONE);
        let [launch] = &launched()[..] else {
            panic!("one launch")
        };
        assert_eq!(session_arg(launch), Some(GONE), "{launch:?}");
        assert_eq!(opencode.created(), 0);
    }

    #[tokio::test]
    async fn a_preview_of_a_gone_opencode_session_creates_and_binds_nothing() {
        let repo = opencode_agent_bound_to_gone();
        let before = snapshot(repo.path());
        let opencode = OpenCode::recorded();
        let preview = start_opencode_browser2(repo.path(), true, &opencode)
            .await
            .expect("print returns the launch");
        let shown = session_arg(&preview).unwrap();
        assert!(
            shown != GONE && is_opencode_session_id(shown),
            "{preview:?}"
        );
        assert_eq!(opencode.created(), 0);
        assert_eq!(snapshot(repo.path()), before);
    }

    /// A start that judged the binding gone finds, under the lock, that a
    /// concurrent start already replaced it: the newer one is kept.
    #[test]
    fn a_gone_binding_replaced_meanwhile_keeps_the_newer_one() {
        let repo = opencode_agent_bound_to_gone();
        let judged = crate::agent_store::binding(repo.path(), &browser2())
            .unwrap()
            .unwrap();
        let newer = SessionId::parse("ses_def0ffe86ffdNewerAAAAAAAAA").unwrap();
        crate::agent_store::bind_session_to_agent(repo.path(), &browser2(), Tool::OpenCode, &newer)
            .unwrap();
        let opencode = OpenCode::recorded();
        let s =
            opencode_session_to_resume(repo.path(), &browser2(), None, &judged, false, &opencode)
                .unwrap();
        assert_eq!(s.id, newer);
        assert_eq!(opencode.created(), 0);
        assert_eq!(
            crate::agent_store::binding(repo.path(), &browser2())
                .unwrap()
                .map(|s| s.id),
            Some(newer)
        );
    }

    const PROFILE_CONFIG: &str = r#"{"model":"m/k","experimental":{"background_compaction":true}}"#;

    /// `env` gives OpenCode [`PROFILE_CONFIG`] with the idle unload disabled.
    fn assert_kept_loaded(env: &BTreeMap<String, String>, what: &str) {
        let content = env
            .get(crate::cli::opencode_launch::CONFIG_CONTENT)
            .unwrap_or_else(|| panic!("{what}: no config content in {env:?}"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(content).unwrap(),
            serde_json::json!({
                "model": "m/k",
                "experimental": {"background_compaction": true, "location_idle_timeout": false}
            }),
            "{what}"
        );
    }

    /// A fresh start's `session.create` and its pane both run under the
    /// profile's config with the idle unload disabled: whichever starts
    /// OpenCode's shared service decides its config.
    #[tokio::test]
    async fn a_fresh_opencode_start_keeps_its_location_loaded() {
        for server in [&[][..], &["--standalone"]] {
            let repo = opencode_agent(server, Some(PROFILE_CONFIG));
            let opencode = OpenCode::recorded();
            start_opencode_browser2(repo.path(), false, &opencode).await;
            let [launch] = &launched()[..] else {
                panic!("one launch")
            };
            assert_kept_loaded(&launch.env_overrides, "the pane");
            let envs = opencode.envs.lock().unwrap();
            assert!(!envs.is_empty(), "{server:?}");
            for env in envs.iter() {
                assert_kept_loaded(env, "an OpenCode call");
            }
        }
    }

    /// A resume reads OpenCode's store, tells a shared server again of its
    /// binding, and launches, each under the same config.
    #[tokio::test]
    async fn an_opencode_resume_keeps_its_location_loaded() {
        let repo = opencode_agent(&[], Some(PROFILE_CONFIG));
        let gone = SessionId::parse(GONE).unwrap();
        crate::agent_store::bind_session_to_agent(repo.path(), &browser2(), Tool::OpenCode, &gone)
            .unwrap();
        let standing = serde_json::json!({ "clank": { "bound": "browser2" } });
        let opencode = OpenCode::recorded().holding(GONE, repo.path(), Some(standing));
        start_opencode_browser2(repo.path(), false, &opencode).await;
        let [launch] = &launched()[..] else {
            panic!("one launch")
        };
        assert_eq!(session_arg(launch), Some(GONE), "{launch:?}");
        assert_kept_loaded(&launch.env_overrides, "the pane");
        assert_eq!(
            *opencode.calls.lock().unwrap(),
            [
                format!("session.get {GONE}"),
                format!("session.update {GONE}")
            ]
        );
        let envs = opencode.envs.lock().unwrap();
        assert_eq!(envs.len(), 3, "a store read and two calls");
        for env in envs.iter() {
            assert_kept_loaded(env, "an OpenCode call or store read");
        }
    }

    /// The preview a person reads composes the same environment.
    #[tokio::test]
    async fn an_opencode_preview_shows_its_location_kept_loaded() {
        let repo = opencode_agent(&["--standalone"], Some(PROFILE_CONFIG));
        let preview = start_opencode_browser2(repo.path(), true, &NoApiCalls)
            .await
            .expect("print returns the launch");
        assert_kept_loaded(&preview.env_overrides, "the preview");
    }

    #[test]
    fn a_bootstrap_launch_keeps_its_location_loaded() {
        let desc = desc_with(
            Tool::OpenCode,
            Some(LaunchConfig {
                command: None,
                args: vec![],
                env: BTreeMap::from([(
                    crate::cli::opencode_launch::CONFIG_CONTENT.to_string(),
                    PROFILE_CONFIG.to_string(),
                )]),
                ..Default::default()
            }),
        );
        let c = compose_bootstrap_launch(Path::new("/repo"), &label("kimi"), &desc).unwrap();
        assert_kept_loaded(&c.env_overrides, "a bootstrap launch");
        for tool in [Tool::Claude, Tool::Codex, Tool::Grok, Tool::Agy] {
            let c = compose_bootstrap_launch(
                Path::new("/repo"),
                &label("phantom"),
                &desc_with(tool, None),
            )
            .unwrap();
            assert!(
                !c.env_overrides
                    .contains_key(crate::cli::opencode_launch::CONFIG_CONTENT),
                "{tool:?}"
            );
        }
    }

    /// A git repo whose `browser2` is a Claude agent launched through a
    /// stand-in that only answers `--version`, with its home and profile
    /// in the tempdir: a real start there runs everything but the exec.
    fn claude_agent() -> tempfile::TempDir {
        claude_agent_with(|repo| {
            serde_json::json!({
                "HOME": repo.join("home"),
                "CLAUDE_CONFIG_DIR": repo.join("profile"),
            })
        })
    }

    /// [`claude_agent`] with the launch environment `env` names for the repo.
    fn claude_agent_with(env: impl Fn(&Path) -> serde_json::Value) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let repo = tempfile::tempdir().unwrap();
        crate::git_plumbing::init_repo(repo.path()).unwrap();
        let program = repo.path().join("claude-stand-in");
        std::fs::write(&program, "#!/bin/sh\nprintf '2.1.0 (Claude Code)\\n'\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let launch = serde_json::json!({
            "command": program,
            "env": env(repo.path()),
        });
        seed_repo_config(
            repo.path(),
            &serde_json::json!({ "agents": {
                "claude": { "tool": "claude", "role": "master" },
                "browser2": { "tool": "claude", "role": "standby", "launch": launch },
            } })
            .to_string(),
        );
        repo
    }

    fn browser2() -> AgentLabel {
        AgentLabel::parse("browser2").unwrap()
    }

    /// Bind `browser2` to `id`, its transcript recorded when `checked_in`.
    fn bind_claude(repo: &Path, id: &str, checked_in: bool) {
        let sid = SessionId::parse(id).unwrap();
        crate::agent_store::bind_session_to_agent(repo, &browser2(), Tool::Claude, &sid).unwrap();
        if checked_in {
            crate::agent_store::record_transcript(repo, &browser2(), &sid, "/t/a.jsonl").unwrap();
        }
    }

    /// Arm `browser2`'s resume of `OLD_SESSION` as of `m.at`.
    fn set_marker(repo: &Path, m: clank_core::agent_config::ResumePending) {
        assert!(
            crate::agent_store::arm_resume(
                repo,
                &browser2(),
                &SessionId::parse(OLD_SESSION).unwrap(),
                instant(&m.at),
            )
            .unwrap()
        );
    }

    #[derive(Debug, PartialEq)]
    struct Stored {
        session: Option<Session>,
        resume_pending: Option<clank_core::agent_config::ResumePending>,
    }

    fn stored(repo: &Path) -> Stored {
        let (session, resume_pending) =
            crate::agent_store::resume_pending(repo, &browser2()).unwrap();
        Stored {
            session,
            resume_pending,
        }
    }

    async fn start_browser2(repo: &Path, print: bool) -> Option<ComposedLaunch> {
        start_with(
            AgentStartArgs {
                name: "browser2".into(),
                repo: Some(repo.to_path_buf()),
                print,
            },
            Purpose::Start,
            nobody_runs_it,
            &NoApiCalls,
            &NoApiCalls,
            record_launch,
        )
        .await
        .unwrap()
    }

    fn resumes(c: &ComposedLaunch, id: &str) -> bool {
        c.args.windows(2).any(|w| w[0] == "--resume" && w[1] == id)
    }

    fn ago(secs: i64) -> String {
        (time::OffsetDateTime::now_utc() - time::Duration::seconds(secs))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    }

    /// `browser2`'s start that stands, if one does.
    fn standing_start(repo: &Path) -> Option<crate::agent_store::StartAttempt> {
        crate::agent_store::start_attempt(repo, &browser2()).unwrap()
    }

    /// The command a Claude start execs, on the default store its profile
    /// selects by emptying CLAUDE_CONFIG_DIR, hands its child an
    /// environment WITHOUT the variable, whatever the parent's held: the
    /// child cannot read an empty one as its working directory. A custom
    /// store is handed absolute.
    #[tokio::test]
    async fn a_claude_start_hands_its_child_the_store_it_resolved_and_never_an_empty_one() {
        let parent = [
            ("CLAUDE_CONFIG_DIR", "/caller/cfg"),
            ("HOME", "/caller/home"),
        ];
        for (config, expected) in [("", None), ("profile", Some("profile"))] {
            let repo = claude_agent_with(
                |_| serde_json::json!({ "HOME": "home", "CLAUDE_CONFIG_DIR": config }),
            );
            let root = dunce::canonicalize(repo.path()).unwrap();
            start_browser2(repo.path(), false).await;
            let [launch] = &launched()[..] else {
                panic!("one launch")
            };
            let child = launch_spec(launch, Some(&root)).get_environment_over(parent);
            let var = |key: &str| child.get(std::ffi::OsStr::new(key)).cloned();
            assert_eq!(
                var("CLAUDE_CONFIG_DIR"),
                expected.map(|dir| root.join(dir).into_os_string()),
                "{config:?}"
            );
            assert_eq!(var("HOME"), Some(root.join("home").into_os_string()));
            let store = expected.map_or_else(|| root.join("home/.claude"), |dir| root.join(dir));
            let settings = std::fs::read_to_string(store.join("settings.json")).unwrap();
            assert!(
                !crate::cli::setup::clank_hook_entries(
                    &serde_json::from_str(&settings).unwrap(),
                    "SessionStart"
                )
                .is_empty(),
                "the store the child uses has clank's hooks: {config:?}"
            );
            assert_eq!(standing_start(repo.path()).unwrap().store, Some(store));
        }
    }

    /// Every real start of a Claude agent awaits its check-in, a fresh one
    /// included: it records which start it is, the process it becomes and
    /// the store it expects, and hands that start's id to its session's
    /// hooks. A start repeated replaces it with its own.
    #[tokio::test]
    async fn a_fresh_start_awaits_its_check_in_and_a_repeated_start_replaces_it() {
        let repo = claude_agent();
        let root = dunce::canonicalize(repo.path()).unwrap();
        start_browser2(repo.path(), false).await;
        let [first] = &launched()[..] else {
            panic!("one launch")
        };
        let armed = standing_start(repo.path()).expect("a fresh start is armed");
        assert_eq!(
            first
                .env_overrides
                .get(crate::agent_env::ENV_CLANK_START_ATTEMPT),
            Some(&armed.id)
        );
        assert_eq!(armed.resumes, None);
        assert_eq!(armed.cwd, root);
        assert_eq!(armed.store, Some(repo.path().join("profile")));
        assert_eq!(
            armed.process.as_ref().map(|p| p.pid),
            Some(std::process::id() as i32),
            "exec keeps this process's pid"
        );

        start_browser2(repo.path(), false).await;
        let [second] = &launched()[..] else {
            panic!("one launch")
        };
        let replaced = standing_start(repo.path()).unwrap();
        assert_ne!(replaced.id, armed.id);
        assert_eq!(
            second
                .env_overrides
                .get(crate::agent_env::ENV_CLANK_START_ATTEMPT),
            Some(&replaced.id)
        );
    }

    /// A preview writes nothing: no start is armed, and no repository is
    /// made where there is none. It shows the environment the start would
    /// hand its child, the store variable removed.
    #[tokio::test]
    async fn a_preview_arms_nothing_and_creates_no_repository() {
        let repo =
            claude_agent_with(|_| serde_json::json!({ "HOME": "home", "CLAUDE_CONFIG_DIR": "" }));
        std::fs::remove_dir_all(repo.path().join(".git")).unwrap();
        let preview = start_browser2(repo.path(), true).await.unwrap();
        assert!(
            preview.env_unset.contains("CLAUDE_CONFIG_DIR"),
            "{preview:?}"
        );
        assert!(standing_start(repo.path()).is_none());
        assert!(!repo.path().join(".git").exists());
        assert!(launched().is_empty());
    }

    /// A spawn asks for the master's start, the pane's launch replaces it
    /// with its own, and its exec fails, in the pane, where the spawner is
    /// not. The failure is recorded on that start with the error exec
    /// returned, so the parent's next look at the child, which the record's
    /// write itself sets off, is told the concrete cause at once, long
    /// before the start's window, let alone the attendance's `--expect`.
    #[tokio::test]
    async fn a_failed_exec_after_a_spawn_request_reaches_the_parent_at_once() {
        let repo = claude_agent();
        let root = dunce::canonicalize(repo.path()).unwrap();
        let asked = crate::agent_store::request_start(
            &root,
            &browser2(),
            Tool::Claude,
            time::OffsetDateTime::now_utc(),
        )
        .unwrap();
        let failed = start_with(
            AgentStartArgs {
                name: "browser2".into(),
                repo: Some(root.clone()),
                print: false,
            },
            Purpose::Start,
            nobody_runs_it,
            &NoApiCalls,
            &NoApiCalls,
            failed_exec,
        )
        .await;
        assert!(failed.is_err());
        let standing = standing_start(&root).unwrap();
        assert_ne!(standing.id, asked.id, "the launch's own start");
        assert_eq!(
            standing.failed.as_deref(),
            Some("No such file or directory")
        );
        let observed = crate::cli::attend_child::observe(
            &clank_core::turn_policy::ChildTarget {
                repo: root.display().to_string(),
                until: clank_core::turn_policy::Until::Reply,
                mark: Default::default(),
            },
            None,
        );
        let told: Vec<&str> = observed.stalls.iter().map(|s| s.line.as_str()).collect();
        assert_eq!(
            told,
            ["`browser2` did not start: its launch failed: No such file or directory"]
        );
        assert_eq!(observed.next_due, None, "nothing left to wait for");
        assert!(
            time::OffsetDateTime::now_utc() < standing.window().unwrap().1,
            "told inside the window"
        );
    }

    /// The start's directory, holding the agent's roster but no repository
    /// at all, gets one, said in one line; a repository around it, or one
    /// that cannot be told apart from none, is never covered by a new one.
    #[tokio::test]
    async fn a_start_makes_only_a_genuinely_absent_repository() {
        let repo = claude_agent();
        std::fs::remove_dir_all(repo.path().join(".git")).unwrap();
        start_browser2(repo.path(), false).await;
        assert_eq!(launched().len(), 1);
        assert!(matches!(
            crate::git_io::discover(repo.path()),
            crate::git_io::Discovery::WorkTree(root)
                if dunce::canonicalize(&root).unwrap() == dunce::canonicalize(repo.path()).unwrap()
        ));

        let outer = claude_agent();
        let inner = outer.path().join("inner");
        std::fs::create_dir(&inner).unwrap();
        std::fs::rename(outer.path().join(".clank"), inner.join(".clank")).unwrap();
        start_browser2(&inner, false).await;
        assert_eq!(launched().len(), 1);
        assert!(
            !inner.join(".git").exists(),
            "no repository nested in another"
        );

        let broken = claude_agent();
        std::fs::remove_dir_all(broken.path().join(".git")).unwrap();
        std::fs::write(broken.path().join(".git"), "gitdir: /nowhere/at/all\n").unwrap();
        let refused = start_with(
            AgentStartArgs {
                name: "browser2".into(),
                repo: Some(broken.path().to_path_buf()),
                print: false,
            },
            Purpose::Start,
            nobody_runs_it,
            &NoApiCalls,
            &NoApiCalls,
            record_launch,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{refused:#}").contains("cannot be told"),
            "{refused:#}"
        );
        assert!(launched().is_empty());
        assert!(standing_start(broken.path()).is_none());
        assert!(broken.path().join(".git").is_file(), "left as it was");
    }

    /// Codex trust that cannot be written refuses the start, naming the
    /// profile's config; trust already decided is left as it is.
    #[test]
    fn codex_trust_that_cannot_be_written_refuses_and_a_decision_stands() {
        let repo = tempfile::tempdir().unwrap();
        crate::git_plumbing::init_repo(repo.path()).unwrap();
        let profile = tempfile::tempdir().unwrap();
        std::fs::create_dir(profile.path().join("config.toml")).unwrap();
        let refused = pre_launch_codex_trust(repo.path(), profile.path()).unwrap_err();
        assert!(
            format!("{refused:#}").contains("config.toml"),
            "{refused:#}"
        );

        let decided = tempfile::tempdir().unwrap();
        let root = crate::cli::fork::main_repo_root(repo.path()).unwrap();
        let config = format!(
            "[projects.\"{}\"]\ntrust_level = \"untrusted\"\n",
            root.display()
        );
        std::fs::write(decided.path().join("config.toml"), &config).unwrap();
        pre_launch_codex_trust(repo.path(), decided.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(decided.path().join("config.toml")).unwrap(),
            config
        );
    }

    /// A real start pins Claude's store absolute in the launch's
    /// environment, and a background-session query for the same agent asks
    /// that very store: a relative HOME under the repo, a relative profile
    /// there, and an emptied profile left as Claude's default.
    #[tokio::test]
    async fn a_start_and_its_background_query_name_one_store() {
        for config in [Some("profile"), Some(""), None] {
            let repo = claude_agent_with(|_| match config {
                Some(dir) => serde_json::json!({ "HOME": "home", "CLAUDE_CONFIG_DIR": dir }),
                None => serde_json::json!({ "HOME": "home" }),
            });
            let root = dunce::canonicalize(repo.path()).unwrap();
            start_browser2(repo.path(), false).await;
            let [launch] = &launched()[..] else {
                panic!("one launch")
            };
            let pinned = |key: &str| launch.env_overrides.get(key).cloned();
            let home = root.join("home").to_string_lossy().into_owned();
            assert_eq!(pinned("HOME"), Some(home), "{config:?}");
            let profile = read_repo(repo.path()).agents[&browser2()].launch.clone();
            let query = ClaudeQuery::for_launch(&root, profile.as_ref());
            for key in ["HOME", "CLAUDE_CONFIG_DIR"] {
                assert_eq!(query.var(key), pinned(key).as_deref(), "{key} {config:?}");
                assert_eq!(
                    query.removes(key),
                    launch.env_unset.contains(key),
                    "{key} {config:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_real_bound_claude_start_arms_its_resume() {
        let repo = claude_agent();
        bind_claude(repo.path(), OLD_SESSION, true);
        assert_eq!(start_browser2(repo.path(), false).await.map(|_| ()), None);
        let [launch] = &launched()[..] else {
            panic!("one launch")
        };
        assert!(resumes(launch, OLD_SESSION), "{launch:?}");
        let armed = stored(repo.path());
        assert!(armed.resume_pending.is_some());
        assert_eq!(armed.session.unwrap().id.as_str(), OLD_SESSION);
    }

    #[tokio::test]
    async fn a_binding_with_no_recorded_transcript_is_resumed_unarmed() {
        let repo = claude_agent();
        bind_claude(repo.path(), OLD_SESSION, false);
        start_browser2(repo.path(), false).await;
        assert!(resumes(&launched()[0], OLD_SESSION));
        assert_eq!(stored(repo.path()).resume_pending, None);
    }

    /// A retry inside the window resumes again, and does not push the
    /// window back.
    #[tokio::test]
    async fn a_young_marker_resumes_and_keeps_its_first_attempt() {
        let repo = claude_agent();
        bind_claude(repo.path(), OLD_SESSION, true);
        let first = marker(&ago(10));
        set_marker(repo.path(), first.clone());
        start_browser2(repo.path(), false).await;
        assert!(resumes(&launched()[0], OLD_SESSION));
        assert_eq!(stored(repo.path()).resume_pending, Some(first));
    }

    #[tokio::test]
    async fn a_resume_that_never_checked_in_is_forgotten_and_starts_fresh() {
        let repo = claude_agent();
        bind_claude(repo.path(), OLD_SESSION, true);
        set_marker(repo.path(), marker(&ago(120)));
        start_browser2(repo.path(), false).await;
        let [launch] = &launched()[..] else {
            panic!("one launch")
        };
        assert!(
            !launch
                .args
                .iter()
                .any(|a| a == "--resume" || a == OLD_SESSION),
            "{launch:?}"
        );
        assert_eq!(
            launch.env_overrides.get("CLANK_AGENT").map(String::as_str),
            Some("browser2")
        );
        let after = stored(repo.path());
        assert_eq!((after.session, after.resume_pending), (None, None));
    }

    #[tokio::test]
    async fn print_neither_judges_nor_arms() {
        let repo = claude_agent();
        bind_claude(repo.path(), OLD_SESSION, true);
        let before = stored(repo.path());
        let shown = start_browser2(repo.path(), true).await.unwrap();
        assert!(resumes(&shown, OLD_SESSION));
        assert_eq!(stored(repo.path()), before, "unarmed");
        set_marker(repo.path(), marker(&ago(120)));
        let before = stored(repo.path());
        let shown = start_browser2(repo.path(), true).await.unwrap();
        assert!(resumes(&shown, OLD_SESSION), "not judged: {shown:?}");
        assert_eq!(stored(repo.path()), before, "nothing cleared");
        assert!(launched().is_empty());
    }

    #[tokio::test]
    async fn a_fork_launch_arms_nothing() {
        let repo = claude_agent();
        crate::cli::fork::save_fork_spec(
            repo.path(),
            &browser2(),
            &crate::cli::fork::ForkSpec {
                fork_request: None,
                tool: Tool::Claude,
                from_session: Some(SUCCESSOR.into()),
                prompt: "forked".into(),
                grok: None,
            },
        )
        .unwrap();
        start_browser2(repo.path(), false).await;
        let launch = &launched()[0];
        assert!(
            launch.args.iter().any(|a| a.contains("forked")),
            "{launch:?}"
        );
        assert!(!crate::cli::fork::fork_spec_path(repo.path(), &browser2()).exists());
        assert_eq!(stored(repo.path()).resume_pending, None);
    }

    /// Bound to `OLD_SESSION`, armed at 00:00:00, judged at 00:01:00:
    /// `race` lands between that judgment and the release, which must
    /// then clear nothing and launch nothing.
    fn a_change_after_the_judgment(race: impl FnOnce(&Path)) -> (Stored, Stored) {
        let repo = tempfile::tempdir().unwrap();
        bind_claude(repo.path(), OLD_SESSION, true);
        crate::agent_store::arm_resume(
            repo.path(),
            &browser2(),
            &SessionId::parse(OLD_SESSION).unwrap(),
            instant("2026-11-03T00:00:00Z"),
        )
        .unwrap();
        let now = instant("2026-11-03T00:01:00Z");
        let judged = stored(repo.path());
        let session = judged.session.clone().unwrap();
        assert!(never_checked_in(
            judged.resume_pending.as_ref(),
            now,
            &Holder::Nobody
        ));
        race(repo.path());
        let raced = stored(repo.path());
        let err = start_fresh_after_unconfirmed(
            repo.path(),
            &browser2(),
            &desc(Tool::Claude),
            &session,
            now,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("changed"), "{err:#}");
        (raced, stored(repo.path()))
    }

    #[test]
    fn a_rebind_after_the_judgment_is_neither_cleared_nor_superseded() {
        let (raced, after) = a_change_after_the_judgment(|repo| bind_claude(repo, SUCCESSOR, true));
        assert_eq!(after.session.as_ref().unwrap().id.as_str(), SUCCESSOR);
        assert_eq!(after, raced);
    }

    #[test]
    fn a_check_in_after_the_judgment_keeps_the_binding() {
        let (raced, after) = a_change_after_the_judgment(|repo| {
            crate::agent_store::resume_checked_in(
                repo,
                &browser2(),
                &SessionId::parse(OLD_SESSION).unwrap(),
            )
            .unwrap();
        });
        assert_eq!(after.resume_pending, None);
        assert_eq!(after.session.as_ref().unwrap().id.as_str(), OLD_SESSION);
        assert_eq!(after, raced);
    }

    #[test]
    fn a_fresh_arm_after_the_judgment_keeps_the_binding() {
        let (raced, after) = a_change_after_the_judgment(|repo| {
            let sid = SessionId::parse(OLD_SESSION).unwrap();
            crate::agent_store::resume_checked_in(repo, &browser2(), &sid).unwrap();
            crate::agent_store::arm_resume(
                repo,
                &browser2(),
                &sid,
                instant("2026-11-03T00:00:30Z"),
            )
            .unwrap();
        });
        assert_eq!(after.resume_pending, Some(marker("2026-11-03T00:00:30Z")));
        assert_eq!(after.session.as_ref().unwrap().id.as_str(), OLD_SESSION);
        assert_eq!(after, raced);
    }
}
