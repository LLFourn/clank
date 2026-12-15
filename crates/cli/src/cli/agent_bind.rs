//! `clank agent bind <label> --session <id>` — bind a named session to
//! a roster label on someone else's behalf.
//!
//! `clank as` binds the CALLER's session, read from its environment, and
//! names the caller's pane. An orchestrator reattaching a child team has
//! neither to offer: the session is one it found in a tool's store, and
//! its own pane and session are not the child's. So nothing here reads a
//! session variable or touches a pane; the tool and the store come from
//! the roster, and the session must be in that store before anything is
//! written.

use std::path::Path;

use clank_core::ids::{AgentLabel, SessionId};
use clank_core::vocab::Tool;

use super::{AgentBindArgs, resolve_repo};
use crate::agent_env::Ambient;
use crate::agent_store::bind_session_to_agent;

pub(super) fn run(args: AgentBindArgs) -> anyhow::Result<()> {
    let repo = resolve_repo(args.repo.as_deref())?;
    let label = AgentLabel::parse(&args.label)
        .map_err(|e| anyhow::anyhow!("invalid agent label `{}`: {e}", args.label))?;
    let session = SessionId::parse(&args.session)
        .map_err(|e| anyhow::anyhow!("invalid session id `{}`: {e}", args.session))?;
    let request = Request {
        label,
        session,
        tool: args.tool.map(Tool::from),
        unprobed: args.force,
    };
    for line in bind(&repo, &request, &crate::agent_env::Process)? {
        println!("{line}");
    }
    Ok(())
}

struct Request {
    label: AgentLabel,
    session: SessionId,
    /// `None` is the label's roster tool.
    tool: Option<Tool>,
    /// Bind even though the tool's store cannot be read.
    unprobed: bool,
}

/// Bind `request.session` to `request.label` in `repo`, or refuse with
/// the binding as it was. `env` is the caller's environment, which a launch
/// profile inherits where it sets nothing of its own; its session
/// variables are never read.
fn bind(repo: &Path, request: &Request, env: &dyn Ambient) -> anyhow::Result<Vec<String>> {
    let label = &request.label;
    let Some(set) = crate::agent_store::try_resolve_via_team(repo)? else {
        anyhow::bail!(
            "{} has no master agent, so `{label}` is on no roster. Nothing was bound.",
            repo.display()
        );
    };
    let Some(desc) = super::agent::find_in_set(&set, label) else {
        anyhow::bail!(
            "no agent `{label}` on {}'s roster (it has: {}). Nothing was bound.",
            repo.display(),
            super::agent::registered_labels(&set).join(", ")
        );
    };
    let tool = request.tool.unwrap_or(desc.tool);
    let id = request.session.as_str();
    let store = crate::session_probe::store_root(&tool, desc.launch.as_ref(), repo, env);
    let place = match &store {
        Some(store) => format!("the {} store under {}", tool.as_str(), store.display()),
        None => format!("any {} store (no HOME to look under)", tool.as_str()),
    };
    match crate::session_probe::session_jsonl_exists(&tool, id, store.as_deref()) {
        Some(true) => {}
        Some(false) => anyhow::bail!(
            "{} session {id} is not in {place}, so `{label}` could not resume it. \
             Nothing was bound.",
            tool.as_str()
        ),
        None if request.unprobed => {}
        None => anyhow::bail!(
            "clank cannot read {}'s session store, so whether {id} exists is unknown. \
             Nothing was bound; pass --force to bind it unchecked.",
            tool.as_str()
        ),
    }
    let outcome = bind_session_to_agent(repo, label, tool, &request.session)?;
    let mut said = vec![format!(
        "bound {} session {id} to agent `{label}` in {}",
        tool.as_str(),
        repo.display()
    )];
    said.extend(
        outcome
            .cleared_from
            .iter()
            .map(|other| format!("  (cleared stale binding on `{other}`)")),
    );
    if tool != desc.tool {
        said.push(format!(
            "`{label}` is configured for {}, so its next start runs {} fresh rather than \
             resuming this session",
            desc.tool.as_str(),
            desc.tool.as_str()
        ));
    }
    Ok(said)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_env::Stated;
    use crate::cli::teams_config::{AgentDescription, RosterRole};
    use clank_core::agent_config::LaunchConfig;

    const OLD: &str = "01a16cdd-5f28-7bd2-b895-7122737638ce";
    const NAMED: &str = "01a16cfb-9a15-7801-a3de-671cc0308ebb";
    const CALLERS: &str = "019b0000-0000-7000-8000-00000000c0de";

    fn label(s: &str) -> AgentLabel {
        AgentLabel::parse(s).unwrap()
    }

    /// A repo whose master `boss` runs claude and whose `child` runs
    /// `tool` under `launch`, bound to the codex session `OLD`.
    fn repo(tool: Tool, launch: Option<LaunchConfig>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        crate::git_plumbing::init_repo(dir.path()).unwrap();
        for (name, tool, launch, role) in [
            ("boss", Tool::Claude, None, RosterRole::Master),
            ("child", tool, launch, RosterRole::Commit),
        ] {
            crate::cli::agent::add_repo_roster_agent(
                dir.path(),
                &label(name),
                AgentDescription {
                    tool,
                    launch,
                    initial_prompt: None,
                },
                role,
            )
            .unwrap();
        }
        bind_session_to_agent(
            dir.path(),
            &label("child"),
            Tool::Codex,
            &SessionId::parse(OLD).unwrap(),
        )
        .unwrap();
        dir
    }

    fn codex_rollout(home: &Path, id: &str) {
        let day = home.join(".codex/sessions/2026/12/16");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join(format!("rollout-2026-12-16T00-00-00-{id}.jsonl")),
            b"",
        )
        .unwrap();
    }

    fn claude_transcript(home: &Path, id: &str) {
        let project = home.join(".claude/projects/-r");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(format!("{id}.jsonl")), b"").unwrap();
    }

    /// A caller whose HOME is `home` and who is itself inside every
    /// tool's session, as an orchestrator running in agy is.
    fn caller(home: &Path) -> Stated {
        Stated::saying(&[
            ("ANTIGRAVITY_CONVERSATION_ID", CALLERS),
            ("CODEX_THREAD_ID", CALLERS),
            ("CLAUDE_CODE_SESSION_ID", CALLERS),
            ("CLANK_AGENT", "boss"),
        ])
        .at(home, home)
    }

    fn request(session: &str) -> Request {
        Request {
            label: label("child"),
            session: SessionId::parse(session).unwrap(),
            tool: None,
            unprobed: false,
        }
    }

    fn bound(repo: &Path, name: &str) -> Option<(Tool, String)> {
        crate::agent_store::binding(repo, &label(name))
            .unwrap()
            .map(|s| (s.tool, s.id.as_str().to_string()))
    }

    /// The named session is bound under the roster's tool, whatever
    /// session the caller's environment says it is in: no label gets the
    /// caller's session.
    #[test]
    fn the_named_session_is_bound_whatever_the_caller_is_in() {
        let repo = repo(Tool::Codex, None);
        let home = tempfile::tempdir().unwrap();
        codex_rollout(home.path(), NAMED);
        codex_rollout(home.path(), CALLERS);
        bind(repo.path(), &request(NAMED), &caller(home.path())).unwrap();
        assert_eq!(
            bound(repo.path(), "child"),
            Some((Tool::Codex, NAMED.into()))
        );
        assert_eq!(bound(repo.path(), "boss"), None);
    }

    /// A session the store does not hold is refused, and the label keeps
    /// the session it had.
    #[test]
    fn a_missing_session_keeps_the_old_binding() {
        let repo = repo(Tool::Codex, None);
        let home = tempfile::tempdir().unwrap();
        let err = bind(repo.path(), &request(NAMED), &caller(home.path())).unwrap_err();
        assert!(format!("{err:#}").contains("Nothing was bound"), "{err:#}");
        assert_eq!(bound(repo.path(), "child"), Some((Tool::Codex, OLD.into())));
    }

    /// A rollout codex has compressed is still the session codex resumes.
    #[test]
    fn a_compressed_rollout_is_bound() {
        let repo = repo(Tool::Codex, None);
        let home = tempfile::tempdir().unwrap();
        let day = home.path().join(".codex/sessions/2026/07/02");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join(format!("rollout-2026-07-02T00-00-00-{NAMED}.jsonl.zst")),
            b"",
        )
        .unwrap();
        bind(repo.path(), &request(NAMED), &caller(home.path())).unwrap();
        assert_eq!(
            bound(repo.path(), "child"),
            Some((Tool::Codex, NAMED.into()))
        );
    }

    /// A launch profile with its own HOME is where the session is looked
    /// for: one only in the caller's HOME is refused, one in the profile's
    /// is bound.
    #[test]
    fn the_profiles_home_is_the_store() {
        let launch = LaunchConfig {
            env: [("HOME".to_string(), ".child-home".to_string())].into(),
            ..LaunchConfig::default()
        };
        let repo = repo(Tool::Codex, Some(launch));
        let home = tempfile::tempdir().unwrap();
        codex_rollout(home.path(), NAMED);
        let err = bind(repo.path(), &request(NAMED), &caller(home.path())).unwrap_err();
        assert!(format!("{err:#}").contains(".child-home"), "{err:#}");
        assert_eq!(bound(repo.path(), "child"), Some((Tool::Codex, OLD.into())));

        codex_rollout(&repo.path().join(".child-home"), NAMED);
        bind(repo.path(), &request(NAMED), &caller(home.path())).unwrap();
        assert_eq!(
            bound(repo.path(), "child"),
            Some((Tool::Codex, NAMED.into()))
        );
    }

    /// A profile's CODEX_HOME, absolute or relative to the repo, is the
    /// store looked in: a session only under the caller's HOME/.codex is
    /// refused, one under the profile's CODEX_HOME is bound.
    #[test]
    fn the_profiles_codex_home_is_the_store() {
        for relative in [false, true] {
            let scratch = tempfile::tempdir().unwrap();
            let absolute = scratch.path().join("profile");
            let codex_home = match relative {
                true => ".codex-profile".to_string(),
                false => absolute.to_string_lossy().into_owned(),
            };
            let launch = LaunchConfig {
                env: [("CODEX_HOME".to_string(), codex_home)].into(),
                ..LaunchConfig::default()
            };
            let repo = repo(Tool::Codex, Some(launch));
            let store = match relative {
                true => repo.path().join(".codex-profile"),
                false => absolute.clone(),
            };
            let home = tempfile::tempdir().unwrap();
            codex_rollout(home.path(), NAMED);
            let err = bind(repo.path(), &request(NAMED), &caller(home.path())).unwrap_err();
            assert!(
                format!("{err:#}").contains(&*store.to_string_lossy()),
                "{err:#}"
            );
            assert_eq!(bound(repo.path(), "child"), Some((Tool::Codex, OLD.into())));

            let day = store.join("sessions/2026/12/16");
            std::fs::create_dir_all(&day).unwrap();
            std::fs::write(
                day.join(format!("rollout-2026-12-16T00-00-00-{NAMED}.jsonl")),
                b"",
            )
            .unwrap();
            bind(repo.path(), &request(NAMED), &caller(home.path())).unwrap();
            assert_eq!(
                bound(repo.path(), "child"),
                Some((Tool::Codex, NAMED.into())),
                "relative: {relative}"
            );
        }
    }

    /// `--tool` picks the store looked in and the tool bound: a claude
    /// transcript binds as claude where the roster says codex.
    #[test]
    fn a_named_tool_is_looked_for_in_its_own_store() {
        let repo = repo(Tool::Codex, None);
        let home = tempfile::tempdir().unwrap();
        claude_transcript(home.path(), NAMED);
        let mut req = request(NAMED);
        assert!(bind(repo.path(), &req, &caller(home.path())).is_err());
        req.tool = Some(Tool::Claude);
        let said = bind(repo.path(), &req, &caller(home.path())).unwrap();
        assert_eq!(
            bound(repo.path(), "child"),
            Some((Tool::Claude, NAMED.into()))
        );
        assert!(
            said.iter().any(|l| l.contains("runs codex fresh")),
            "{said:?}"
        );
    }

    /// A Claude agent whose profile names its own CLAUDE_CONFIG_DIR keeps
    /// its sessions there: a session only under HOME/.claude is refused
    /// with the old binding kept, and one under the profile's directory is
    /// bound.
    #[test]
    fn a_claude_profiles_config_dir_is_its_store() {
        let home = tempfile::tempdir().unwrap();
        let custom = home.path().join("custom-claude");
        let launch = LaunchConfig {
            env: [(
                "CLAUDE_CONFIG_DIR".to_string(),
                custom.to_string_lossy().into_owned(),
            )]
            .into(),
            ..LaunchConfig::default()
        };
        let repo = repo(Tool::Claude, Some(launch));
        claude_transcript(home.path(), NAMED);
        let err = bind(repo.path(), &request(NAMED), &caller(home.path())).unwrap_err();
        assert!(format!("{err:#}").contains("custom-claude"), "{err:#}");
        assert_eq!(bound(repo.path(), "child"), Some((Tool::Codex, OLD.into())));

        let project = custom.join("projects/-r");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(format!("{NAMED}.jsonl")), b"").unwrap();
        bind(repo.path(), &request(NAMED), &caller(home.path())).unwrap();
        assert_eq!(
            bound(repo.path(), "child"),
            Some((Tool::Claude, NAMED.into()))
        );
    }

    /// A relative HOME the caller passes on is resolved under the repo, as
    /// the agent's launch there resolves it.
    #[test]
    fn an_inherited_relative_home_is_under_the_repo() {
        let repo = repo(Tool::Claude, None);
        claude_transcript(&repo.path().join("rel-home"), NAMED);
        let cwd = tempfile::tempdir().unwrap();
        let env = Stated::saying(&[("HOME", "rel-home")]).at(Path::new("rel-home"), cwd.path());
        bind(repo.path(), &request(NAMED), &env).unwrap();
        assert_eq!(
            bound(repo.path(), "child"),
            Some((Tool::Claude, NAMED.into()))
        );
    }

    /// A store clank cannot read is no evidence either way: refused
    /// unless forced, the old binding kept.
    #[test]
    fn an_unreadable_store_needs_force() {
        let repo = repo(Tool::OpenCode, None);
        let home = tempfile::tempdir().unwrap();
        let mut req = request("ses_0123456789abcdef");
        let err = bind(repo.path(), &req, &caller(home.path())).unwrap_err();
        assert!(format!("{err:#}").contains("--force"), "{err:#}");
        assert_eq!(bound(repo.path(), "child"), Some((Tool::Codex, OLD.into())));
        req.unprobed = true;
        bind(repo.path(), &req, &caller(home.path())).unwrap();
        assert_eq!(
            bound(repo.path(), "child"),
            Some((Tool::OpenCode, "ses_0123456789abcdef".into()))
        );
    }

    /// Off the roster there is no tool or profile to look the session up
    /// by, so nothing is bound.
    #[test]
    fn a_label_off_the_roster_is_refused() {
        let repo = repo(Tool::Codex, None);
        let home = tempfile::tempdir().unwrap();
        codex_rollout(home.path(), NAMED);
        let mut req = request(NAMED);
        req.label = label("stranger");
        assert!(bind(repo.path(), &req, &caller(home.path())).is_err());
        assert_eq!(bound(repo.path(), "stranger"), None);
    }
}
