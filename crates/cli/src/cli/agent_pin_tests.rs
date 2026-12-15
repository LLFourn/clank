use std::path::Path;

use super::*;

fn label(s: &str) -> AgentLabel {
    AgentLabel::parse(s).unwrap()
}

fn cli(argv: &[&str]) -> crate::cli::command::Command {
    use clap::Parser as _;
    crate::cli::command::Cli::try_parse_from(argv.iter().copied())
        .unwrap()
        .command
}

fn add_args(argv: &[&str]) -> AgentAddArgs {
    let mut full = vec!["clank", "agent", "add"];
    full.extend_from_slice(argv);
    match cli(&full) {
        crate::cli::command::Command::Agent(a) => match a.command {
            AgentCmd::Add(a) => a,
            other => panic!("{other:?}"),
        },
        _ => panic!("not an agent command"),
    }
}

fn config_args(argv: &[&str]) -> AgentConfigArgs {
    let mut full = vec!["clank", "agent", "config"];
    full.extend_from_slice(argv);
    match cli(&full) {
        crate::cli::command::Command::Agent(a) => match a.command {
            AgentCmd::Config(a) => a,
            other => panic!("{other:?}"),
        },
        _ => panic!("not an agent command"),
    }
}

fn library_args(argv: &[&str]) -> crate::cli::TeamAgentAddArgs {
    let mut full = vec!["clank", "team", "agent", "add"];
    full.extend_from_slice(argv);
    match cli(&full) {
        crate::cli::command::Command::Team(t) => match t.command {
            crate::cli::TeamCmd::Agent(a) => match a.command {
                crate::cli::TeamAgentCmd::Add(a) => a,
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        },
        _ => panic!("not a team command"),
    }
}

/// A repo whose roster is `claude` (master) and `web`, a codex standby
/// with a launch profile.
fn seeded() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    crate::git_plumbing::init_repo(repo.path()).unwrap();
    std::fs::create_dir_all(repo.path().join(".clank")).unwrap();
    std::fs::write(
        repo.path().join(".clank/config.json"),
        r#"{ "agents": {
            "claude": { "tool": "claude", "role": "master" },
            "web": { "tool": "codex", "role": "standby",
                     "launch": { "args": ["--profile", "deep"], "env": { "A": "1" } } },
            "oc": { "tool": "opencode", "role": "standby" }
        } }"#,
    )
    .unwrap();
    repo
}

fn config_bytes(repo: &Path) -> String {
    std::fs::read_to_string(repo.join(".clank/config.json")).unwrap()
}

fn launch_of(repo: &Path, name: &str) -> Option<LaunchConfig> {
    crate::agent_store::repo_config::read(repo)
        .unwrap()
        .unwrap()
        .agents[&label(name)]
        .launch
        .clone()
}

fn change(repo: &Path, argv: &[&str]) -> anyhow::Result<()> {
    match launch_request(&config_args(argv))? {
        LaunchRequest::Change(c) => set_repo_launch(repo, &label(argv[0]), &c),
        LaunchRequest::Show => panic!("{argv:?} only shows"),
    }
}

#[test]
fn a_pin_is_set_and_cleared_keeping_the_rest_of_the_launch() {
    let repo = seeded();
    change(
        repo.path(),
        &["web", "--model", "gpt-6.3-astra", "--effort", "xhigh"],
    )
    .unwrap();
    let launch = launch_of(repo.path(), "web").unwrap();
    assert_eq!(launch.model.as_deref(), Some("gpt-6.3-astra"));
    assert_eq!(launch.effort.as_deref(), Some("xhigh"));
    assert_eq!(launch.args, ["--profile", "deep"], "the profile is kept");
    assert_eq!(launch.env.keys().collect::<Vec<_>>(), ["A"]);

    change(repo.path(), &["web", "--", "--no-alt-screen"]).unwrap();
    let launch = launch_of(repo.path(), "web").unwrap();
    assert_eq!(launch.args, ["--no-alt-screen"], "the profile is replaced");
    assert!(launch.env.is_empty());
    assert_eq!(
        launch.model.as_deref(),
        Some("gpt-6.3-astra"),
        "a pin outlives a new profile"
    );

    change(repo.path(), &["web", "--clear-model"]).unwrap();
    let launch = launch_of(repo.path(), "web").unwrap();
    assert_eq!(launch.model, None);
    assert_eq!(launch.effort.as_deref(), Some("xhigh"));

    change(repo.path(), &["web", "--clear-effort", "--", ""]).unwrap();
    let launch = launch_of(repo.path(), "web").unwrap();
    assert_eq!((launch.model, launch.effort), (None, None));

    change(repo.path(), &["web", "--model", "m"]).unwrap();
    change(repo.path(), &["web", "--clear"]).unwrap();
    assert_eq!(
        launch_of(repo.path(), "web"),
        None,
        "clear is the bare tool, pins included"
    );
}

#[test]
fn a_pin_alone_is_a_launch_and_clearing_it_leaves_none() {
    let repo = seeded();
    change(repo.path(), &["claude", "--effort", "max"]).unwrap();
    assert_eq!(
        launch_of(repo.path(), "claude"),
        Some(LaunchConfig {
            effort: Some("max".into()),
            ..Default::default()
        })
    );
    change(repo.path(), &["claude", "--clear-effort"]).unwrap();
    assert_eq!(launch_of(repo.path(), "claude"), None);
}

#[test]
fn clearing_conflicts_with_setting() {
    for argv in [
        &[
            "clank",
            "agent",
            "config",
            "web",
            "--model",
            "m",
            "--clear-model",
        ][..],
        &[
            "clank",
            "agent",
            "config",
            "web",
            "--effort",
            "e",
            "--clear-effort",
        ],
        &["clank", "agent", "config", "web", "--clear", "--model", "m"],
    ] {
        use clap::Parser as _;
        assert!(
            crate::cli::command::Cli::try_parse_from(argv.iter().copied()).is_err(),
            "{argv:?}"
        );
    }
}

/// Each refusal leaves the roster byte for byte as it was.
#[test]
fn an_unlaunchable_pin_is_refused_before_anything_is_written() {
    let repo = seeded();
    let before = config_bytes(repo.path());
    for (argv, says) in [
        (
            &["oc", "--model", "m/k"][..],
            "OpenCode takes no model at launch",
        ),
        (
            &["claude", "--effort", "ultra"],
            "Claude Code has no effort `ultra`",
        ),
        (
            &["claude", "--model=-x"],
            "is not a model a launch can pass",
        ),
        (
            &["web", "--model", "m", "--", "-m", "other"],
            "already choose Codex's model (`-m`)",
        ),
        (
            &[
                "web",
                "--effort",
                "high",
                "--",
                "-c",
                "model_reasoning_effort=low",
            ],
            "already choose Codex's effort (`-c`)",
        ),
        (
            &[
                "web",
                "--effort",
                "high",
                "--",
                "-c=model_reasoning_effort=low",
            ],
            "already choose Codex's effort",
        ),
        (
            &["web", "--model", "m", "--", "-c=model=\"other\""],
            "already choose Codex's model",
        ),
    ] {
        let err = format!("{:#}", change(repo.path(), argv).unwrap_err());
        assert!(err.contains(says), "{argv:?}: {err}");
        assert_eq!(config_bytes(repo.path()), before, "{argv:?} wrote");
    }
    change(repo.path(), &["web", "--", "-m", "other"]).unwrap();
    let err = format!(
        "{:#}",
        change(repo.path(), &["web", "--model", "m"]).unwrap_err()
    );
    assert!(
        err.contains("already choose"),
        "a pin beside the kept raw choice: {err}"
    );
}

#[test]
fn agent_add_pins_inline_and_over_a_library_description() {
    let repo = seeded();
    let path = repo.path().to_str().unwrap();
    add(add_args(&[
        "rev", "--tool", "claude", "--model", "opus", "--effort", "high", "--repo", path,
    ]))
    .unwrap();
    let launch = launch_of(repo.path(), "rev").unwrap();
    assert_eq!(
        (launch.model.as_deref(), launch.effort.as_deref()),
        (Some("opus"), Some("high"))
    );

    let home = tempfile::tempdir().unwrap();
    declare_global_agent(
        home.path(),
        &label("lib"),
        AgentDescription {
            tool: Tool::Codex,
            launch: Some(LaunchConfig {
                args: vec!["--profile".into(), "deep".into()],
                effort: Some("low".into()),
                ..Default::default()
            }),
            initial_prompt: None,
        },
    )
    .unwrap();
    add_with_home(
        add_args(&["lib", "--model", "gpt-6.3-astra", "--repo", path]),
        Some(home.path()),
    )
    .unwrap();
    let launch = launch_of(repo.path(), "lib").unwrap();
    assert_eq!(launch.model.as_deref(), Some("gpt-6.3-astra"));
    assert_eq!(launch.effort.as_deref(), Some("low"), "the library's own");
    assert_eq!(launch.args, ["--profile", "deep"]);

    let before = config_bytes(repo.path());
    let err = add(add_args(&[
        "bad", "--tool", "opencode", "--model", "m/k", "--repo", path,
    ]))
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("OpenCode takes no model"),
        "{err:#}"
    );
    assert_eq!(config_bytes(repo.path()), before);
}

#[test]
fn the_library_takes_a_pin_and_refuses_one_its_tool_cannot_launch() {
    let (_, desc) = library_entry(&library_args(&[
        "web",
        "--tool",
        "agy",
        "--model",
        "gemini-4-neon-high",
        "--effort",
        "none",
    ]))
    .unwrap();
    let launch = desc.launch.unwrap();
    assert_eq!(launch.model.as_deref(), Some("gemini-4-neon-high"));
    assert_eq!(
        launch.effort.as_deref(),
        Some("none"),
        "agy lists `none` as an effort"
    );
    let err = library_entry(&library_args(&[
        "web", "--tool", "agy", "--effort", "ultra",
    ]))
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("agy (Antigravity CLI) has no effort"),
        "{err}"
    );
}

/// A hand-edited roster whose pin contradicts its own arguments starts
/// nothing.
#[tokio::test]
async fn a_start_refuses_a_pin_its_arguments_contradict() {
    let repo = tempfile::tempdir().unwrap();
    crate::git_plumbing::init_repo(repo.path()).unwrap();
    std::fs::create_dir_all(repo.path().join(".clank")).unwrap();
    std::fs::write(
        repo.path().join(".clank/config.json"),
        r#"{ "agents": { "claude": { "tool": "claude", "role": "master",
              "launch": { "args": ["--model", "sonnet"], "model": "opus" } } } }"#,
    )
    .unwrap();
    fn nobody(_: Option<&Session>, _: &AgentLabel, _: &Path, _: ClaudeQuery) -> Holder {
        Holder::Nobody
    }
    fn never(c: ComposedLaunch, _: Option<&Path>) -> anyhow::Result<()> {
        panic!("launched {c:?}")
    }
    let err = start_with(
        AgentStartArgs {
            name: "claude".into(),
            repo: Some(repo.path().to_path_buf()),
            print: true,
        },
        Purpose::Preview,
        nobody,
        &crate::cli::opencode_fork::Cli,
        &crate::cli::agy_fork::Cli::default(),
        never,
    )
    .await
    .unwrap_err();
    let err = format!("{err:#}");
    assert!(err.contains("cannot be started as configured"), "{err}");
    assert!(err.contains("already choose Claude Code's model"), "{err}");
}

fn pinned(model: &str, effort: &str) -> LaunchConfig {
    LaunchConfig {
        model: Some(model.into()),
        effort: Some(effort.into()),
        ..Default::default()
    }
}

fn desc_of(tool: Tool, launch: LaunchConfig) -> AgentDescription {
    AgentDescription {
        tool,
        launch: Some(launch),
        initial_prompt: None,
    }
}

fn session(tool: Tool, id: &str) -> Session {
    Session {
        id: clank_core::ids::SessionId::parse(id).unwrap(),
        tool,
        updated_at: "2026-12-16T00:00:00Z".into(),
        transcript: None,
    }
}

const CODEX_PIN: [&str; 4] = [
    "--model",
    "gpt-6.3-astra",
    "-c",
    "model_reasoning_effort=\"xhigh\"",
];

/// A codex pin rides after the `resume` and `fork` subcommands, whose own
/// `-m`/`-c` codex 0.177.3 lists, and at the top level of a fresh launch.
#[test]
fn a_codex_pin_is_on_every_launch_after_its_subcommand() {
    let launch = pinned("gpt-6.3-astra", "xhigh");
    let at = |args: &[String], sub: &str| {
        let sub = args.iter().position(|a| a == sub).unwrap();
        let pin = args.windows(4).position(|w| w == CODEX_PIN).unwrap();
        assert!(pin > sub, "{args:?}");
    };

    let fresh = compose_bootstrap_launch(
        Path::new("/repo"),
        &label("web"),
        &desc_of(Tool::Codex, launch.clone()),
    )
    .unwrap();
    assert!(
        fresh.args.windows(4).any(|w| w == CODEX_PIN),
        "{:?}",
        fresh.args
    );

    let sid = "bbbbbbbb-1111-2222-3333-444444444444";
    let resumed = compose_launch(
        Path::new("/repo"),
        &label("web"),
        &session(Tool::Codex, sid),
        Some(&launch),
        Some("go"),
    );
    at(&resumed.args, "resume");
    assert_eq!(
        resumed.args.last().map(String::as_str),
        Some("repo · web — go")
    );

    let home = tempfile::tempdir().unwrap();
    let day = home.path().join(".codex/sessions/2026/12/16");
    std::fs::create_dir_all(&day).unwrap();
    std::fs::write(day.join(format!("rollout-{sid}.jsonl")), "{}\n").unwrap();
    let spec = crate::cli::fork::ForkSpec {
        fork_request: None,
        grok: None,
        tool: Tool::Codex,
        from_session: Some(sid.into()),
        prompt: "orient".into(),
    };
    let forked = compose_fork_launch(
        &label("web"),
        &spec,
        &desc_of(Tool::Codex, launch),
        Path::new("/wt"),
        &crate::agent_env::StoreCaller::Home(Some(home.path())),
    );
    at(&forked.args, "fork");
}

#[test]
fn a_claude_pin_is_on_fresh_resumed_and_forked_launches() {
    let launch = pinned("opus", "max");
    let pin = ["--model", "opus", "--effort", "max"];
    let has = |args: &[String]| assert!(args.windows(4).any(|w| w == pin), "{args:?}");
    has(&compose_bootstrap_launch(
        Path::new("/repo"),
        &label("c"),
        &desc_of(Tool::Claude, launch.clone()),
    )
    .unwrap()
    .args);
    let sid = "aaaaaaaa-1111-2222-3333-444444444444";
    has(&compose_launch(
        Path::new("/repo"),
        &label("c"),
        &session(Tool::Claude, sid),
        Some(&launch),
        None,
    )
    .args);
    let home = tempfile::tempdir().unwrap();
    let projects = home.path().join(".claude/projects/p");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(projects.join(format!("{sid}.jsonl")), "{}\n").unwrap();
    let spec = crate::cli::fork::ForkSpec {
        fork_request: None,
        grok: None,
        tool: Tool::Claude,
        from_session: Some(sid.into()),
        prompt: "orient".into(),
    };
    let forked = compose_fork_launch(
        &label("c"),
        &spec,
        &desc_of(Tool::Claude, launch),
        Path::new("/wt"),
        &crate::agent_env::StoreCaller::Home(Some(home.path())),
    );
    has(&forked.args);
    assert!(forked.args.iter().any(|a| a == "--fork-session"));
}

#[test]
fn grok_and_agy_pins_ride_their_resumes() {
    let grok = compose_launch(
        Path::new("/repo"),
        &label("g"),
        &session(Tool::Grok, "cccccccc-1111-2222-3333-444444444444"),
        Some(&pinned("grok-4.7", "high")),
        None,
    );
    assert!(
        grok.args
            .windows(4)
            .any(|w| w == ["--model", "grok-4.7", "--reasoning-effort", "high"]),
        "{:?}",
        grok.args
    );
    let prepared = compose_prepared_grok(
        Path::new("/repo"),
        &label("g"),
        &desc_of(Tool::Grok, pinned("grok-4.7", "high")),
        &crate::cli::grok_launch::Prepared {
            id: "cccccccc-1111-2222-3333-444444444444".into(),
            resume: true,
            prompt: "orient".into(),
        },
    );
    assert!(
        prepared
            .args
            .windows(2)
            .any(|w| w == ["--model", "grok-4.7"]),
        "{:?}",
        prepared.args
    );
    let agy = compose_launch(
        Path::new("/repo"),
        &label("a"),
        &session(Tool::Agy, "432e3230-0fe6-4203-8cbf-f9863b53e417"),
        Some(&pinned("gemini-4-neon-high", "high")),
        Some("go"),
    );
    let conversation = agy.args.iter().position(|a| a == "--conversation").unwrap();
    let model = agy.args.iter().position(|a| a == "--model").unwrap();
    let prompt = agy
        .args
        .iter()
        .position(|a| a == crate::cli::agy_launch::PROMPT_FLAG)
        .unwrap();
    assert!(conversation < model && model < prompt, "{:?}", agy.args);
}

#[test]
fn no_pin_adds_nothing_to_a_launch() {
    for tool in Tool::ALL {
        assert_eq!(pin_args(tool, None).unwrap(), Vec::<String>::new());
        assert_eq!(
            pin_args(tool, Some(&LaunchConfig::default())).unwrap(),
            Vec::<String>::new(),
            "{tool:?}"
        );
    }
}

/// A clone is the same agent: its pin comes with it.
#[test]
fn a_clone_keeps_its_sources_pin() {
    let repo = seeded();
    change(repo.path(), &["web", "--model", "gpt-6.3-astra"]).unwrap();
    clone_repo_agent(
        repo.path(),
        None,
        &label("web"),
        &label("web-2"),
        None,
        true,
    )
    .unwrap();
    assert_eq!(
        launch_of(repo.path(), "web-2"),
        launch_of(repo.path(), "web")
    );
}

#[test]
fn a_listing_says_each_pin() {
    let words = pin_words(&pinned("a b", "high"));
    assert_eq!(words, ["--model 'a b'", "--effort high"]);
    assert_eq!(
        describe_launch(Tool::Codex, Some(&pinned("m", "e"))),
        "cmd:  codex (the tool's own)\nargs:\nmodel: m (pinned)\neffort: e (pinned)"
    );
}

/// `agent list` carries the pin and what the bound session's record last
/// named, read from the store the agent's own launch selects.
#[test]
fn the_list_shows_each_pin_beside_the_recorded_model() {
    let repo = seeded();
    let home = tempfile::tempdir().unwrap();
    change(repo.path(), &["web", "--model", "gpt-6.3-astra"]).unwrap();
    let sid = "01a279b9-6e52-7733-9ec9-32ca2420deb2";
    crate::agent_store::state::tests::bind(
        &crate::agent_store::agents_root(repo.path()).join("web"),
        Tool::Codex,
        sid,
    );
    let rollout = home
        .path()
        .join(format!(".codex/sessions/2026/12/15/rollout-x-{sid}.jsonl"));
    std::fs::create_dir_all(rollout.parent().unwrap()).unwrap();
    std::fs::write(
        &rollout,
        r#"{"timestamp":"2099-01-01T00:00:00Z","type":"turn_context","payload":{"model":"gpt-6-astra"}}"#,
    )
    .unwrap();
    let caller = crate::agent_env::Stated::saying(&[]).at(home.path(), home.path());
    let rows = list_rows(repo.path(), &caller).unwrap();
    let web = rows.iter().find(|r| r.label == "web").unwrap();
    assert_eq!(web.model.brief(), "gpt-6-astra, pinned gpt-6.3-astra");
    let claude = rows.iter().find(|r| r.label == "claude").unwrap();
    assert_eq!(claude.model.brief(), "", "no pin and nothing bound");
    let json = serde_json::to_value(web).unwrap();
    assert_eq!(json["model"]["pinned_model"], "gpt-6.3-astra");
    assert_eq!(json["model"]["recorded"]["model"], "gpt-6-astra");
}
