use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::*;
use crate::cli::fork::{ForkSpec, fork_spec_path, load_fork_spec};

const SID: &str = "aaaaaaaa-1111-2222-3333-444444444444";

fn label(s: &str) -> AgentLabel {
    AgentLabel::parse(s).unwrap()
}

fn agent_dir(repo: &Path, name: &str) -> PathBuf {
    crate::agent_store::agents_root(repo).join(name)
}

/// A repo whose roster is `alice` (master, claude, with a launch
/// profile) and `bob` (commit reviewer, codex).
fn roster(repo: &Path) {
    std::fs::create_dir_all(repo.join(".clank")).unwrap();
    std::fs::write(
        repo.join(".clank/config.json"),
        r#"{ "agents": {
            "alice": { "tool": "claude", "role": "master",
                       "launch": { "args": ["--agent", "opus"] },
                       "initial_prompt": "hello" },
            "bob": { "tool": "codex", "role": "commit" }
        } }"#,
    )
    .unwrap();
}

fn bind(repo: &Path, name: &str, tool: Tool, sid: &str) {
    crate::agent_store::state::tests::bind(&agent_dir(repo, name), tool, sid);
}

/// A HOME in which `SID` is a live claude transcript.
fn home_with_claude_session() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let projects = home.path().join(".claude/projects/p");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(projects.join(format!("{SID}.jsonl")), "{}\n").unwrap();
    home
}

fn timer() -> clank_core::agent_config::WaitEventSource {
    clank_core::agent_config::WaitEventSource::Timer(clank_core::agent_config::TimerSource {
        interrupt: false,
        interrupt_message: None,
        name: "nightly".into(),
        due_at: "2026-12-14T00:00:00Z".into(),
        repeat_every: None,
        content: None,
    })
}

/// The master `alice`, bound to `SID`, with an auto-mode override and a
/// wake source of its own.
fn bound_master(repo: &Path) {
    roster(repo);
    bind(repo, "alice", Tool::Claude, SID);
    crate::agent_store::update_agent_config(repo, &label("alice"), |c| {
        c.auto_mode = Some(AutoMode::On);
        c.wait_events = vec![timer()];
    })
    .unwrap();
}

/// Every file under `root` but the config lock, which a transaction
/// creates on first use and which holds nothing.
fn tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|n| n != "config.lock") {
                out.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    out
}

fn config_bytes(repo: &Path) -> Vec<u8> {
    std::fs::read(repo.join(".clank/config.json")).unwrap()
}

fn clone(
    repo: &Path,
    home: Option<&Path>,
    from: &str,
    name: &str,
    tier: Option<ReviewKind>,
    fresh: bool,
) -> anyhow::Result<()> {
    let out = clone_repo_agent(repo, home, &label(from), &label(name), tier, fresh);
    forget_roster_lock(repo);
    out
}

fn forget_roster_lock(repo: &Path) {
    let canonical = dunce::canonicalize(repo).unwrap();
    let _ = std::fs::remove_file(crate::cli::monitor::runtime_path(&canonical, "roster"));
}

fn spec(repo: &Path, name: &str) -> ForkSpec {
    load_fork_spec(repo, &label(name))
        .unwrap()
        .expect("a fork spec")
}

#[test]
fn cloning_the_master_forks_its_session_into_a_standby() {
    let repo = tempfile::tempdir().unwrap();
    let home = home_with_claude_session();
    bound_master(repo.path());

    clone(
        repo.path(),
        Some(home.path()),
        "alice",
        "carol",
        None,
        false,
    )
    .unwrap();

    let roster = read_roster(repo.path());
    let carol = &roster.agents[&label("carol")];
    let alice = &roster.agents[&label("alice")];
    assert_eq!(carol.role, RosterRole::Standby);
    assert_eq!(carol.tool, Tool::Claude);
    assert_eq!(carol.launch, alice.launch);
    assert_eq!(carol.initial_prompt.as_deref(), Some("hello"));
    assert_eq!(alice.role, RosterRole::Master, "the source keeps its role");

    let cfg = load_agent_config(repo.path(), &label("carol"))
        .unwrap()
        .expect("the settings are copied");
    assert_eq!(cfg.auto_mode, Some(AutoMode::On));
    assert!(cfg.wait_events.is_empty(), "{:?}", cfg.wait_events);
    assert_eq!(
        crate::agent_store::binding(repo.path(), &label("carol")).unwrap(),
        None,
        "the binding is never copied"
    );

    let spec = spec(repo.path(), "carol");
    assert_eq!(spec.tool, Tool::Claude);
    assert_eq!(spec.from_session.as_deref(), Some(SID));
    assert!(
        spec.prompt.contains("You are now `carol`"),
        "{}",
        spec.prompt
    );
    assert!(
        spec.prompt.contains("You are not `alice`"),
        "{}",
        spec.prompt
    );
    assert!(spec.prompt.contains("not the master"), "{}", spec.prompt);
    assert!(spec.prompt.contains("clank as carol"), "{}", spec.prompt);
}

/// A source still bound to the tool it used before its roster entry
/// changed tools: the clone launches the configured tool, so it starts
/// fresh in that tool with its own orientation, and its start keeps the
/// spec instead of retiring it as another tool's.
#[test]
fn a_binding_to_another_tool_is_superseded_not_forked() {
    for fresh in [false, true] {
        let repo = tempfile::tempdir().unwrap();
        let home = home_with_claude_session();
        roster(repo.path());
        bind(repo.path(), "alice", Tool::Codex, SID);

        clone(
            repo.path(),
            Some(home.path()),
            "alice",
            "carol",
            None,
            fresh,
        )
        .unwrap();

        let carol = read_roster(repo.path()).agents[&label("carol")].clone();
        assert_eq!(carol.tool, Tool::Claude, "fresh {fresh}");
        let started = fork_intent(repo.path(), &label("carol"), carol.tool, None, false)
            .unwrap()
            .unwrap_or_else(|| panic!("the start keeps the clone's spec (fresh {fresh})"));
        assert_eq!(started.tool, Tool::Claude, "fresh {fresh}");
        assert_eq!(started.from_session, None, "fresh {fresh}");
        assert!(
            started.prompt.contains("You are now `carol`"),
            "{}",
            started.prompt
        );
    }
}

#[test]
fn a_source_without_an_override_leaves_the_clone_inheriting() {
    let repo = tempfile::tempdir().unwrap();
    let home = home_with_claude_session();
    roster(repo.path());
    bind(repo.path(), "alice", Tool::Claude, SID);

    clone(
        repo.path(),
        Some(home.path()),
        "alice",
        "carol",
        None,
        false,
    )
    .unwrap();

    assert!(
        !crate::agent_store::agent_config_path(repo.path(), &label("carol")).exists(),
        "no override to copy, so no config: the clone inherits the default"
    );
    assert_eq!(
        spec(repo.path(), "carol").from_session.as_deref(),
        Some(SID)
    );
}

#[test]
fn a_fresh_clone_forks_no_session() {
    let repo = tempfile::tempdir().unwrap();
    let home = home_with_claude_session();
    bound_master(repo.path());

    clone(repo.path(), Some(home.path()), "alice", "carol", None, true).unwrap();

    let spec = spec(repo.path(), "carol");
    assert_eq!(spec.from_session, None);
    assert!(
        spec.prompt.contains("You are now `carol`"),
        "{}",
        spec.prompt
    );
}

/// An agy master bound to `SID`, which agy's store under the returned
/// HOME holds.
fn bound_agy(repo: &Path) -> tempfile::TempDir {
    std::fs::create_dir_all(repo.join(".clank")).unwrap();
    std::fs::write(
        repo.join(".clank/config.json"),
        r#"{ "agents": { "ag": { "tool": "agy", "role": "master" } } }"#,
    )
    .unwrap();
    bind(repo, "ag", Tool::Agy, SID);
    let home = tempfile::tempdir().unwrap();
    let store = home.path().join(".gemini/antigravity-cli/conversations");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join(format!("{SID}.db")), b"").unwrap();
    home
}

#[test]
fn an_agy_source_is_cloned_with_its_conversation() {
    let repo = tempfile::tempdir().unwrap();
    let home = bound_agy(repo.path());

    clone(repo.path(), Some(home.path()), "ag", "ag-2", None, false).unwrap();

    let spec = spec(repo.path(), "ag-2");
    assert_eq!(spec.tool, Tool::Agy);
    assert_eq!(spec.from_session.as_deref(), Some(SID));
    assert!(spec.prepares_child());
    assert_eq!(spec.fork_request, None, "nothing is asked before a start");
    assert!(
        spec.prompt
            .contains("A request left unanswered at the end of your history was `ag`'s"),
        "{}",
        spec.prompt
    );
    assert!(
        !spec.prompt.contains("clank as"),
        "the child is bound before it launches: {}",
        spec.prompt
    );
}

#[test]
fn a_fresh_agy_clone_forks_no_conversation() {
    let repo = tempfile::tempdir().unwrap();
    let home = bound_agy(repo.path());

    clone(repo.path(), Some(home.path()), "ag", "ag-2", None, true).unwrap();

    let spec = spec(repo.path(), "ag-2");
    assert_eq!(spec.from_session, None);
    assert!(!spec.prepares_child());
    assert!(!spec.prompt.contains("unanswered"), "{}", spec.prompt);
}

/// An agy source whose conversation is stored only under its launch
/// profile's HOME, not the caller's: the clone keeps the source, and its
/// preparation asks the agy of that same HOME.
#[tokio::test]
async fn a_profile_local_agy_conversation_is_cloned_by_that_profiles_agy() {
    use crate::cli::agy_fork::tests::{CHILD, Fake};
    let repo = tempfile::tempdir().unwrap();
    let caller = tempfile::tempdir().unwrap();
    let profile = bound_agy(repo.path());
    let launch = LaunchConfig {
        command: None,
        args: Vec::new(),
        env: [(
            "HOME".to_string(),
            profile.path().to_string_lossy().into_owned(),
        )]
        .into(),
        ..Default::default()
    };
    std::fs::write(
        repo.path().join(".clank/config.json"),
        serde_json::json!({ "agents": { "ag": {
            "tool": "agy", "role": "master", "launch": launch,
        } } })
        .to_string(),
    )
    .unwrap();

    clone(repo.path(), Some(caller.path()), "ag", "ag-2", None, false).unwrap();

    assert_eq!(spec(repo.path(), "ag-2").from_session.as_deref(), Some(SID));
    let acp = Fake::new(|_| Ok(serde_json::json!({ "sessionId": CHILD })));
    let backend = agy_backend(repo.path(), Some(&launch));
    let child = crate::cli::agy_fork::prepare(repo.path(), &label("ag-2"), &backend, None, &acp)
        .await
        .unwrap();
    assert_eq!(child.id.as_str(), CHILD);
    let calls = acp.calls.lock().unwrap();
    assert_eq!(calls[0].1, SID);
    assert_eq!(
        calls[0].0.env.get("HOME").map(String::as_str),
        profile.path().to_str()
    );
}

#[test]
fn a_grok_source_gets_a_grok_intent_for_this_repo() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".clank")).unwrap();
    std::fs::write(
        repo.path().join(".clank/config.json"),
        r#"{ "agents": { "gk": { "tool": "grok", "role": "commit" } } }"#,
    )
    .unwrap();
    bind(repo.path(), "gk", Tool::Grok, SID);

    clone(repo.path(), None, "gk", "gk-2", None, false).unwrap();

    let spec = spec(repo.path(), "gk-2");
    assert_eq!(spec.from_session.as_deref(), Some(SID));
    let intent = spec.grok.expect("a Grok intent");
    assert_eq!(intent.source_cwd, repo.path());
    assert!(!intent.prepared);
    assert!(
        !spec.prompt.contains("not the master"),
        "a reviewer's clone is not told about the master: {}",
        spec.prompt
    );
}

#[test]
fn a_clone_without_a_tier_is_standby_whatever_the_source_reviews() {
    let repo = tempfile::tempdir().unwrap();
    roster(repo.path());

    clone(repo.path(), None, "bob", "bob-2", None, false).unwrap();
    clone(
        repo.path(),
        None,
        "bob",
        "bob-3",
        Some(ReviewKind::Gate),
        false,
    )
    .unwrap();

    let roster = read_roster(repo.path());
    assert_eq!(roster.agents[&label("bob-2")].role, RosterRole::Standby);
    assert_eq!(roster.agents[&label("bob-3")].role, RosterRole::Gate);
    assert_eq!(roster.agents[&label("bob")].role, RosterRole::Commit);
}

fn read_roster(repo: &Path) -> RepoConfigFile {
    crate::agent_store::repo_config::read(repo)
        .unwrap()
        .unwrap()
}

#[test]
fn a_refused_clone_writes_nothing() {
    let repo = tempfile::tempdir().unwrap();
    bound_master(repo.path());
    let before = tree(repo.path());

    let unknown = clone(repo.path(), None, "zed", "carol", None, false).unwrap_err();
    assert!(
        format!("{unknown:#}").contains("`zed` is not on this repo's roster"),
        "{unknown:#}"
    );
    let duplicate = clone(repo.path(), None, "alice", "bob", None, false).unwrap_err();
    assert!(
        format!("{duplicate:#}").contains("already on this repo's roster"),
        "{duplicate:#}"
    );

    assert_eq!(tree(repo.path()), before);
    assert!(!agent_dir(repo.path(), "carol").exists());
}

fn clone_args(argv: &[&str]) -> Result<AgentCloneArgs, clap::Error> {
    use clap::Parser as _;
    let mut full = vec!["clank", "agent", "clone"];
    full.extend_from_slice(argv);
    let cli = crate::cli::command::Cli::try_parse_from(full)?;
    match cli.command {
        crate::cli::command::Command::Agent(crate::cli::AgentArgs {
            command: crate::cli::AgentCmd::Clone(a),
        }) => Ok(a),
        _ => panic!("not `agent clone`"),
    }
}

#[test]
fn clone_parses_with_and_without_its_flags() {
    let bare = clone_args(&["alice", "carol"]).unwrap();
    assert_eq!((bare.from.as_str(), bare.name.as_str()), ("alice", "carol"));
    assert!(bare.review.is_none());
    assert!(!bare.fresh);

    let full = clone_args(&["alice", "carol", "--review", "plan", "--fresh"]).unwrap();
    assert_eq!(full.review.map(ReviewKind::from), Some(ReviewKind::Plan));
    assert!(full.fresh);

    assert!(
        clone_args(&["alice", "carol", "--review", "master"]).is_err(),
        "there is no master tier to clone into"
    );
}

#[test]
fn an_invalid_name_is_refused_before_anything_is_written() {
    let repo = tempfile::tempdir().unwrap();
    bound_master(repo.path());
    let before = tree(repo.path());
    let repo_arg = repo.path().to_str().unwrap();

    let err = clone_with(
        clone_args(&["alice", "carol/2", "--repo", repo_arg]).unwrap(),
        crate::agent_env::StoreCaller::Home(None),
    )
    .unwrap_err();

    assert!(
        format!("{err:#}").contains("invalid agent label"),
        "{err:#}"
    );
    assert_eq!(tree(repo.path()), before);
}

#[test]
fn the_seed_is_on_disk_before_the_entry_is_published() {
    let repo = tempfile::tempdir().unwrap();
    let home = home_with_claude_session();
    bound_master(repo.path());
    let carol = label("carol");
    let mut published = false;

    clone_repo_agent_via(
        repo.path(),
        crate::agent_env::StoreCaller::Home(Some(home.path())),
        &label("alice"),
        &carol,
        None,
        false,
        |roster, name, entry| {
            assert!(
                fork_spec_path(repo.path(), &carol).is_file(),
                "the fork spec is written before the entry is published"
            );
            assert!(
                crate::agent_store::agent_config_path(repo.path(), &carol).is_file(),
                "the copied config is written before the entry is published"
            );
            assert!(!roster.agents.contains_key(&carol));
            published = true;
            publish_entry(roster, name, entry)
        },
    )
    .unwrap();
    forget_roster_lock(repo.path());

    assert!(published);
    assert!(read_roster(repo.path()).agents.contains_key(&carol));
}

/// A source config this build cannot read fails preparation after the
/// fork spec is already written.
fn break_source_config(repo: &Path) {
    std::fs::write(
        crate::agent_store::agent_config_path(repo, &label("alice")),
        "{ not json",
    )
    .unwrap();
}

#[test]
fn a_failed_preparation_publishes_nothing_and_removes_what_it_wrote() {
    let repo = tempfile::tempdir().unwrap();
    bound_master(repo.path());
    break_source_config(repo.path());
    let before = config_bytes(repo.path());

    clone(repo.path(), None, "alice", "carol", None, false).unwrap_err();

    assert_eq!(config_bytes(repo.path()), before);
    assert!(!fork_spec_path(repo.path(), &label("carol")).exists());
    assert!(
        !agent_dir(repo.path(), "carol").exists(),
        "the directory the clone created goes too"
    );
}

/// Restores a directory's permissions when dropped, so a failed
/// assertion still leaves a tempdir that can be removed.
struct ReadOnly(PathBuf);

impl ReadOnly {
    fn set(dir: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        Self(dir.to_path_buf())
    }
}

impl Drop for ReadOnly {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

#[test]
fn a_failed_roster_write_removes_the_seed_it_prepared() {
    let repo = tempfile::tempdir().unwrap();
    let home = home_with_claude_session();
    bound_master(repo.path());
    // The config is replaced by a rename inside `.clank`, so a read-only
    // `.clank` fails exactly the roster write while `.clank/agents`
    // still takes the seed.
    std::fs::File::create(repo.path().join(".clank/config.lock")).unwrap();
    let before = config_bytes(repo.path());
    let carol = label("carol");
    let mut seeded = false;

    let err = {
        let _locked = ReadOnly::set(&repo.path().join(".clank"));
        clone_repo_agent_via(
            repo.path(),
            crate::agent_env::StoreCaller::Home(Some(home.path())),
            &label("alice"),
            &carol,
            None,
            false,
            |roster, name, entry| {
                seeded = fork_spec_path(repo.path(), &carol).is_file()
                    && crate::agent_store::agent_config_path(repo.path(), &carol).is_file();
                publish_entry(roster, name, entry)
            },
        )
        .unwrap_err()
    };
    forget_roster_lock(repo.path());

    assert!(seeded, "the failure came after the seed was written");
    assert!(
        format!("{err:#}").contains("ermission denied"),
        "the roster write itself failed: {err:#}"
    );
    assert_eq!(config_bytes(repo.path()), before);
    assert!(!fork_spec_path(repo.path(), &carol).exists());
    assert!(!crate::agent_store::agent_config_path(repo.path(), &carol).exists());
    assert!(!agent_dir(repo.path(), "carol").exists());
}

#[test]
fn a_published_clone_is_never_overwritten_by_a_second_clone_or_add() {
    let repo = tempfile::tempdir().unwrap();
    let home = home_with_claude_session();
    bound_master(repo.path());
    clone(
        repo.path(),
        Some(home.path()),
        "alice",
        "carol",
        None,
        false,
    )
    .unwrap();
    let first = tree(&agent_dir(repo.path(), "carol"));
    let roster = config_bytes(repo.path());

    let again = clone(repo.path(), Some(home.path()), "bob", "carol", None, true).unwrap_err();
    assert!(
        format!("{again:#}").contains("already on this repo's roster"),
        "{again:#}"
    );
    let add = add_repo_roster_agent(
        repo.path(),
        &label("carol"),
        AgentDescription {
            tool: Tool::Codex,
            launch: None,
            initial_prompt: None,
        },
        RosterRole::Commit,
    )
    .unwrap_err();
    forget_roster_lock(repo.path());
    assert!(
        format!("{add:#}").contains("already on this repo's roster"),
        "{add:#}"
    );

    assert_eq!(tree(&agent_dir(repo.path(), "carol")), first);
    assert_eq!(config_bytes(repo.path()), roster);
}

#[test]
fn a_removed_name_still_holding_launch_state_is_refused_untouched() {
    type Leave = fn(&Path);
    let leftovers: [(&str, Leave); 3] = [
        ("a session binding", |repo| {
            bind(
                repo,
                "carol",
                Tool::Claude,
                "bbbbbbbb-1111-2222-3333-444444444444",
            )
        }),
        ("a pending fork spec", |repo| {
            crate::cli::fork::save_fork_spec(
                repo,
                &label("carol"),
                &ForkSpec {
                    tool: Tool::Claude,
                    from_session: None,
                    prompt: "old".into(),
                    grok: None,
                    fork_request: None,
                },
            )
            .unwrap()
        }),
        ("an agent config", |repo| {
            crate::agent_store::set_auto_mode(repo, &label("carol"), AutoMode::Off).unwrap()
        }),
    ];
    for (what, leave) in leftovers {
        let repo = tempfile::tempdir().unwrap();
        bound_master(repo.path());
        leave(repo.path());
        let held = tree(&agent_dir(repo.path(), "carol"));
        let roster = config_bytes(repo.path());

        let err = clone(repo.path(), None, "alice", "carol", None, false).unwrap_err();

        assert!(format!("{err:#}").contains(what), "{what}: {err:#}");
        assert!(
            format!("{err:#}").contains("pick another name"),
            "{what}: {err:#}"
        );
        assert_eq!(tree(&agent_dir(repo.path(), "carol")), held, "{what}");
        assert_eq!(config_bytes(repo.path()), roster, "{what}");
    }
}

fn retained_feedback(repo: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let feedback = agent_dir(repo, "carol").join("feedback");
    std::fs::create_dir_all(&feedback).unwrap();
    std::fs::write(feedback.join("abc1234.md"), "APPROVE\n\nold review\n").unwrap();
    tree(&agent_dir(repo, "carol"))
}

#[test]
fn a_removed_name_holding_only_history_is_cloned_beside_it() {
    let repo = tempfile::tempdir().unwrap();
    let home = home_with_claude_session();
    bound_master(repo.path());
    let history = retained_feedback(repo.path());

    clone(
        repo.path(),
        Some(home.path()),
        "alice",
        "carol",
        None,
        false,
    )
    .unwrap();

    let now = tree(&agent_dir(repo.path(), "carol"));
    for (path, bytes) in &history {
        assert_eq!(now.get(path), Some(bytes), "{}", path.display());
    }
    assert_eq!(
        spec(repo.path(), "carol").from_session.as_deref(),
        Some(SID)
    );
}

#[test]
fn a_failed_clone_over_history_removes_only_what_it_wrote() {
    let repo = tempfile::tempdir().unwrap();
    bound_master(repo.path());
    let history = retained_feedback(repo.path());
    break_source_config(repo.path());

    clone(repo.path(), None, "alice", "carol", None, false).unwrap_err();

    assert_eq!(tree(&agent_dir(repo.path(), "carol")), history);
    assert!(!read_roster_lossy(repo.path()).contains("carol"));
}

fn read_roster_lossy(repo: &Path) -> String {
    String::from_utf8(config_bytes(repo)).unwrap()
}

/// A Claude master whose launch profile names its own CLAUDE_CONFIG_DIR
/// keeps its sessions there: a clone forks the session stored there, and
/// one only under HOME/.claude is not its own and starts fresh.
#[test]
fn a_custom_config_dir_is_where_the_source_session_is_looked_for() {
    for in_custom in [true, false] {
        let repo = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let custom = home.path().join("custom-claude");
        std::fs::create_dir_all(repo.path().join(".clank")).unwrap();
        std::fs::write(
            repo.path().join(".clank/config.json"),
            serde_json::json!({ "agents": {
                "alice": { "tool": "claude", "role": "master",
                           "launch": { "env": { "CLAUDE_CONFIG_DIR": custom } } },
            } })
            .to_string(),
        )
        .unwrap();
        bind(repo.path(), "alice", Tool::Claude, SID);
        let projects = match in_custom {
            true => custom.join("projects/p"),
            false => home.path().join(".claude/projects/p"),
        };
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(projects.join(format!("{SID}.jsonl")), "{}\n").unwrap();

        clone(
            repo.path(),
            Some(home.path()),
            "alice",
            "carol",
            None,
            false,
        )
        .unwrap();
        let expected = in_custom.then(|| SID.to_string());
        assert_eq!(
            spec(repo.path(), "carol").from_session,
            expected,
            "{in_custom}"
        );
    }
}
