use super::*;
use crate::agent_env::Stated;
use clank_core::wait::WaitItem;
use std::cell::RefCell;

/// A parent clank repo whose master, `boss`, has a bound session, beside a
/// HOME and a directory of inputs, all in one temporary root.
pub(crate) struct World {
    pub(crate) root: tempfile::TempDir,
    pub(crate) parent: PathBuf,
    pub(crate) home: PathBuf,
}

impl World {
    pub(crate) fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("parent");
        let home = root.path().join("home");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        crate::test_git::init(&parent);
        let parent = dunce::canonicalize(&parent).unwrap();
        for (label, role) in [
            ("boss", RosterRole::Master),
            ("helper", RosterRole::Standby),
        ] {
            super::super::agent::add_repo_roster_agent(
                &parent,
                &label_of(label),
                AgentDescription {
                    tool: clank_core::Tool::Claude,
                    launch: None,
                    initial_prompt: None,
                },
                role,
            )
            .unwrap();
        }
        crate::agent_store::bind_session_to_agent(
            &parent,
            &label_of("boss"),
            clank_core::Tool::Claude,
            &session(),
        )
        .unwrap();
        Self { root, parent, home }
    }

    pub(crate) fn input(&self, rel: &str, body: &str) -> PathBuf {
        let path = self.root.path().join("inputs").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        path
    }

    pub(crate) fn dest(&self) -> PathBuf {
        dunce::canonicalize(self.root.path()).unwrap().join("team")
    }

    /// The environment of `boss` running in the parent.
    pub(crate) fn boss(&self) -> Stated {
        Stated::saying(&[("CLANK_AGENT", "boss")]).at(&self.home, &self.parent)
    }

    /// A person at a shell in the parent.
    fn person(&self) -> Stated {
        Stated::default().at(&self.home, &self.parent)
    }
}

pub(crate) fn label_of(raw: &str) -> AgentLabel {
    AgentLabel::parse(raw).unwrap()
}

fn session() -> clank_core::SessionId {
    clank_core::SessionId::parse("boss-session").unwrap()
}

pub(crate) fn ident() -> Ident {
    Ident {
        name: "spawner".into(),
        email: "spawner@test".into(),
    }
}

pub(crate) fn args(argv: &[&str]) -> SpawnArgs {
    use clap::Parser;
    #[derive(Parser, Debug)]
    struct T {
        #[command(flatten)]
        a: SpawnArgs,
    }
    let mut full = vec!["t"];
    full.extend_from_slice(argv);
    T::try_parse_from(full).unwrap().a
}

/// What the seams were handed, in order.
#[derive(Default)]
struct Seen {
    order: Vec<&'static str>,
    armed: Vec<(PathBuf, Control)>,
    /// The master's pending messages when the attendance was armed.
    briefed_when_armed: Vec<usize>,
    opened: Vec<PathBuf>,
}

async fn carried(spawn: &Spawn, in_zellij: bool, open_fails: bool) -> (anyhow::Result<()>, Seen) {
    let seen = RefCell::new(Seen::default());
    let result = carry_out(
        spawn,
        async |parent: &Path, control: Control| -> Result<String, NotDone> {
            let pending = crate::inbox::pending(&spawn.dest, &spawn.master).len();
            let mut seen = seen.borrow_mut();
            seen.order.push("arm");
            seen.briefed_when_armed.push(pending);
            seen.armed.push((parent.to_path_buf(), control));
            Ok("attending".into())
        },
        |open: super::super::OpenArgs| {
            let mut seen = seen.borrow_mut();
            seen.order.push("open");
            seen.opened.push(open.repo.clone().unwrap());
            async move {
                match open_fails {
                    true => anyhow::bail!("zellij refused the tab"),
                    false => Ok(()),
                }
            }
        },
        in_zellij,
    )
    .await;
    (result, seen.into_inner())
}

/// Spawn a claude-mastered team at `world.dest()` from `PROMPT.md` and a
/// brief, as `boss`, with nothing opened: the team's path.
pub(crate) async fn spawned(world: &World) -> PathBuf {
    let seed = world.input("PROMPT.md", "the question\n");
    let brief = world.input("brief.md", "Work it out.\n");
    let dest = world.dest();
    let spawn = prepare(
        &args(&[
            dest.to_str().unwrap(),
            "--tool",
            "claude",
            "--seed",
            seed.to_str().unwrap(),
            "--brief",
            brief.to_str().unwrap(),
        ]),
        &world.boss(),
        |_| Ok(ident()),
    )
    .unwrap();
    carried(&spawn, false, false).await.0.unwrap();
    dest
}

fn git_out(repo: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn messages(repo: &Path, to: &str) -> Vec<WaitItem> {
    crate::inbox::pending(repo, &label_of(to))
}

/// The whole path: a new repository whose only commit is the scaffold and
/// the seed, clean; one master on its roster with the pins asked for and no
/// session of the caller's; the brief queued for it word for word, with its
/// reply route back to the caller; the caller's attendance armed on it,
/// marked at the seed commit, after the brief and before the team opens.
#[tokio::test]
async fn a_spawn_makes_a_clean_briefed_attended_team_and_opens_it_last() {
    let world = World::new();
    let seed = world.input("PROMPT.md", "What is a qubit?\n");
    let notes = world.input("deep/notes.txt", "context\n");
    let brief = world.input("kickoff.md", "# Kickoff\n\nResearch it and reply.\n");
    let dest = world.dest();
    let spawn = prepare(
        &args(&[
            dest.to_str().unwrap(),
            "--tool",
            "claude",
            "--effort",
            "high",
            "--seed",
            seed.to_str().unwrap(),
            "--seed",
            notes.to_str().unwrap(),
            "--brief",
            brief.to_str().unwrap(),
            "--expect",
            "2h",
        ]),
        &world.boss(),
        |_| Ok(ident()),
    )
    .unwrap();
    assert!(!dest.exists(), "preparing writes nothing");
    let (result, seen) = carried(&spawn, true, false).await;
    result.unwrap();

    assert!(crate::git_io::working_tree_clean(&dest).unwrap());
    assert_eq!(
        git_out(&dest, &["ls-tree", "-r", "--name-only", "HEAD"]),
        ".clank/.gitignore\nPROMPT.md\nnotes.txt"
    );
    assert_eq!(git_out(&dest, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(
        git_out(&dest, &["log", "-1", "--format=%an <%ae>|%cn <%ce>"]),
        "spawner <spawner@test>|spawner <spawner@test>"
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("PROMPT.md")).unwrap(),
        "What is a qubit?\n"
    );
    let head = git_out(&dest, &["rev-parse", "HEAD"]);

    let roster = crate::agent_store::repo_config::read(&dest)
        .unwrap()
        .unwrap();
    assert_eq!(
        roster
            .agents
            .keys()
            .map(AgentLabel::as_str)
            .collect::<Vec<_>>(),
        ["claude"]
    );
    let master = &roster.agents[&label_of("claude")];
    assert_eq!(master.role, RosterRole::Master);
    assert_eq!(master.tool, clank_core::Tool::Claude);
    assert_eq!(
        master.launch.as_ref().and_then(|l| l.effort.as_deref()),
        Some("high")
    );
    assert_eq!(
        crate::agent_store::binding(&dest, &label_of("claude")).unwrap(),
        None,
        "the master starts a session of its own"
    );

    let inbox = messages(&dest, "claude");
    assert_eq!(inbox.len(), 1, "{inbox:?}");
    let WaitItem::Message {
        from,
        repo,
        body,
        requires_reply,
        reply_route,
        handle,
        ..
    } = &inbox[0]
    else {
        panic!("{inbox:?}")
    };
    assert_eq!(body, "# Kickoff\n\nResearch it and reply.\n");
    assert_eq!(from.as_deref(), Some("boss"));
    assert_eq!(repo.as_deref(), Some(world.parent.to_str().unwrap()));
    assert!(requires_reply);
    let route = reply_route.as_ref().unwrap();
    assert_eq!(
        (route.repo.as_path(), route.agent.as_str()),
        (world.parent.as_path(), "boss")
    );

    let record = load_record(&dest).unwrap().unwrap();
    assert_eq!(&record.brief, handle);
    assert!(record.briefed);
    assert_eq!(record.base.as_deref(), Some(head.as_str()));

    assert_eq!(seen.order, ["arm", "open"]);
    assert_eq!(
        seen.briefed_when_armed,
        [1],
        "briefed before it is attended"
    );
    assert_eq!(seen.opened, std::slice::from_ref(&dest));
    let (parent, control) = &seen.armed[0];
    assert_eq!(parent, &world.parent);
    let Control::AttendChild {
        author,
        session: armed_session,
        name,
        expect_ms,
        target,
        ..
    } = control
    else {
        panic!("{control:?}")
    };
    assert_eq!(author, "boss");
    assert_eq!(armed_session, &session());
    assert_eq!(name, dest.to_str().unwrap());
    assert_eq!(expect_ms, &7_200_000);
    assert_eq!(target.repo, dest.display().to_string());
    assert_eq!(target.until, Until::Reply);
    assert_eq!(
        target.mark.head.as_ref().map(|h| h.to_string()),
        Some(head),
        "marked at the seed commit, so only what the team does counts"
    );
}

/// A library agent is copied with its configuration, its launch and
/// initial prompt, under the label asked for, with the pins given over
/// its own.
#[tokio::test]
async fn a_library_master_comes_with_its_configuration() {
    let world = World::new();
    super::super::agent::declare_global_agent(
        &world.home,
        &label_of("researcher"),
        AgentDescription {
            tool: clank_core::Tool::Claude,
            launch: super::super::agent::build_launch(
                None,
                vec!["--verbose".into()],
                Default::default(),
                None,
                Some("low".into()),
            ),
            initial_prompt: Some("Be terse.".into()),
        },
    )
    .unwrap();
    let brief = world.input("brief.md", "go\n");
    let dest = world.dest();
    let spawn = prepare(
        &args(&[
            dest.to_str().unwrap(),
            "--agent",
            "researcher",
            "--label",
            "lead",
            "--effort",
            "max",
            "--brief",
            brief.to_str().unwrap(),
            "--until",
            "commit",
        ]),
        &world.boss(),
        |_| Ok(ident()),
    )
    .unwrap();
    carried(&spawn, false, false).await.0.unwrap();
    let roster = crate::agent_store::repo_config::read(&dest)
        .unwrap()
        .unwrap();
    let lead = &roster.agents[&label_of("lead")];
    assert_eq!(lead.initial_prompt.as_deref(), Some("Be terse."));
    let launch = lead.launch.as_ref().unwrap();
    assert_eq!(launch.args, ["--verbose"]);
    assert_eq!(launch.effort.as_deref(), Some("max"));
    assert_eq!(
        git_out(&dest, &["ls-tree", "-r", "--name-only", "HEAD"]),
        ".clank/.gitignore",
        "no seeds: the scaffold alone is the baseline"
    );
    assert_eq!(messages(&dest, "lead").len(), 1);
}

/// Every refusal comes before the destination is touched: nothing is
/// created, and a taken directory keeps what it held.
#[test]
fn a_refused_request_writes_nothing() {
    let world = World::new();
    let brief = world.input("brief.md", "go\n");
    let seed = world.input("a/PROMPT.md", "a\n");
    let twin = world.input("b/PROMPT.md", "b\n");
    let clank = world.input(".clank", "x\n");
    let dest = world.dest();
    let refused = |extra: &[&str], ident: anyhow::Result<Ident>| {
        let mut argv = vec![dest.to_str().unwrap(), "--brief", brief.to_str().unwrap()];
        argv.extend_from_slice(extra);
        match prepare(&args(&argv), &world.boss(), |_| ident) {
            Ok(_) => panic!("{extra:?} was accepted"),
            Err(e) => format!("{e:#}"),
        }
    };
    let ok = || Ok(ident());
    let err = refused(
        &[
            "--tool",
            "claude",
            "--seed",
            seed.to_str().unwrap(),
            "--seed",
            twin.to_str().unwrap(),
        ],
        ok(),
    );
    assert!(err.contains("two seeds are named `PROMPT.md`"), "{err}");
    let err = refused(
        &["--tool", "claude", "--seed", clank.to_str().unwrap()],
        ok(),
    );
    assert!(err.contains("`.clank`"), "{err}");
    let err = refused(&["--tool", "claude", "--effort", "turbo"], ok());
    assert!(err.contains("turbo"), "{err}");
    let err = refused(
        &["--tool", "codex", "--model", "a", "--", "--model", "b"],
        ok(),
    );
    assert!(err.contains("model"), "{err}");
    let err = refused(&["--agent", "nobody"], ok());
    assert!(err.contains("unknown agent `nobody`"), "{err}");
    let err = refused(
        &["--tool", "claude"],
        Err(anyhow::anyhow!("git has no identity to commit with")),
    );
    assert!(err.contains("no identity"), "{err}");
    let err = refused(&["--tool", "claude", "--reply-to", "helper"], ok());
    assert!(
        err.contains("--until reply") && err.contains("`helper`"),
        "{err}"
    );
    assert!(!dest.exists(), "nothing was created");

    std::fs::create_dir(&dest).unwrap();
    std::fs::write(dest.join("mine.txt"), "keep").unwrap();
    let err = refused(&["--tool", "claude"], ok());
    assert!(err.contains("is taken"), "{err}");
    assert_eq!(
        std::fs::read_dir(&dest).unwrap().count(),
        1,
        "the taken directory is as it was"
    );

    let inside = world.parent.join("team");
    let err = match prepare(
        &args(&[
            inside.to_str().unwrap(),
            "--tool",
            "claude",
            "--brief",
            brief.to_str().unwrap(),
        ]),
        &world.boss(),
        |_| Ok(ident()),
    ) {
        Ok(_) => panic!("a team inside the parent was accepted"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("is inside the repository"), "{err}");
    assert!(!inside.exists());
}

/// A spawn that fails to open says what already exists. Run again, it
/// finishes: the commit and roster stand, the brief is not queued twice,
/// whether the record never heard it was or the log has since dropped it,
/// and the team opens. Another
/// request for the same directory is refused.
#[tokio::test]
async fn a_spawn_stopped_after_its_brief_resumes_without_briefing_twice() {
    let world = World::new();
    let seed = world.input("PROMPT.md", "q\n");
    let brief = world.input("brief.md", "Research.\n");
    let dest = world.dest();
    let argv = [
        dest.to_str().unwrap(),
        "--tool",
        "claude",
        "--seed",
        seed.to_str().unwrap(),
        "--brief",
        brief.to_str().unwrap(),
    ];
    let spawn = prepare(&args(&argv), &world.boss(), |_| Ok(ident())).unwrap();
    let (result, seen) = carried(&spawn, true, true).await;
    let err = format!("{:#}", result.unwrap_err());
    for said in [
        dest.display().to_string(),
        "its seed commit".into(),
        "the brief queued for `claude`".into(),
        "`boss` attending it until reply".into(),
        "Run the same command again".into(),
        "zellij refused the tab".into(),
    ] {
        assert!(err.contains(&said), "{said:?} missing from: {err}");
    }
    assert_eq!(seen.order, ["arm", "open"]);
    let head = git_out(&dest, &["rev-parse", "HEAD"]);

    let mut record = load_record(&dest).unwrap().unwrap();
    record.briefed = false;
    save_record(&dest, &record).unwrap();

    let again = prepare(&args(&argv), &world.boss(), |_| Ok(ident())).unwrap();
    let (result, seen) = carried(&again, true, false).await;
    result.unwrap();
    assert_eq!(seen.opened, std::slice::from_ref(&dest));
    assert_eq!(seen.briefed_when_armed, [1]);
    assert_eq!(messages(&dest, "claude").len(), 1, "briefed once");
    assert_eq!(git_out(&dest, &["rev-parse", "HEAD"]), head);
    assert!(load_record(&dest).unwrap().unwrap().briefed);
    assert!(crate::git_io::working_tree_clean(&dest).unwrap());

    std::fs::remove_dir_all(crate::agent_store::agents_root(&dest).join("claude/events")).unwrap();
    let after_compaction = prepare(&args(&argv), &world.boss(), |_| Ok(ident())).unwrap();
    carried(&after_compaction, false, false).await.0.unwrap();
    assert!(
        messages(&dest, "claude").is_empty(),
        "a brief the log no longer holds is still not queued again"
    );

    let other = world.input("other.md", "Something else.\n");
    let mut changed = argv.to_vec();
    changed[6] = other.to_str().unwrap();
    let err = match prepare(&args(&changed), &world.boss(), |_| Ok(ident())) {
        Ok(_) => panic!("a different brief resumed"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("a different request"), "{err}");
}

/// A spawn that stopped before its seed commit, with only its record and
/// an empty repository, finishes from there.
#[tokio::test]
async fn a_spawn_stopped_before_its_commit_finishes_from_there() {
    let world = World::new();
    let brief = world.input("brief.md", "Research.\n");
    let dest = world.dest();
    let argv = [
        dest.to_str().unwrap(),
        "--tool",
        "claude",
        "--brief",
        brief.to_str().unwrap(),
    ];
    let spawn = prepare(&args(&argv), &world.boss(), |_| Ok(ident())).unwrap();
    std::fs::create_dir(&dest).unwrap();
    save_record(
        &dest,
        &Record {
            request: spawn.digest.clone(),
            brief: "kept-handle".into(),
            briefed: false,
            base: None,
            branch: None,
        },
    )
    .unwrap();
    let again = prepare(&args(&argv), &world.boss(), |_| Ok(ident())).unwrap();
    carried(&again, false, false).await.0.unwrap();
    assert_eq!(git_out(&dest, &["rev-list", "--count", "HEAD"]), "1");
    let WaitItem::Message { handle, .. } = &messages(&dest, "claude")[0] else {
        panic!()
    };
    assert_eq!(
        handle, "kept-handle",
        "the handle chosen first is the one used"
    );
}

/// A person at a shell spawns a team nobody attends, and is told so; the
/// brief carries no reply route and no sender, and outside zellij nothing
/// opens.
#[tokio::test]
async fn a_person_spawns_a_team_nobody_attends() {
    let world = World::new();
    let brief = world.input("brief.md", "Research.\n");
    let dest = world.dest();
    let spawn = prepare(
        &args(&[
            dest.to_str().unwrap(),
            "--tool",
            "codex",
            "--brief",
            brief.to_str().unwrap(),
        ]),
        &world.person(),
        |_| Ok(ident()),
    )
    .unwrap();
    assert!(
        spawn
            .attendant
            .as_ref()
            .is_err_and(|why| why.contains("nobody attends")),
        "{:?}",
        spawn.attendant.as_ref().err()
    );
    let (result, seen) = carried(&spawn, false, false).await;
    result.unwrap();
    assert!(seen.order.is_empty(), "nothing armed, nothing opened");
    let WaitItem::Message {
        from,
        requires_reply,
        ..
    } = &messages(&dest, "codex")[0]
    else {
        panic!()
    };
    assert_eq!(from, &None);
    assert!(!requires_reply);
}

/// Two spawns of one directory checked before either began take turns on
/// it: the same request run twice queues one brief, the second run
/// finishing what the first made; a different request finds the directory
/// taken and changes nothing of it; and a directory filled by anything
/// else since the check is left as it was.
#[tokio::test]
async fn spawns_checked_together_never_both_start_fresh() {
    let world = World::new();
    let brief = world.input("brief.md", "Research.\n");
    let other = world.input("other.md", "Something else.\n");
    let dest = world.dest();
    let request = |brief: &Path| {
        prepare(
            &args(&[
                dest.to_str().unwrap(),
                "--tool",
                "claude",
                "--brief",
                brief.to_str().unwrap(),
            ]),
            &world.boss(),
            |_| Ok(ident()),
        )
        .unwrap()
    };
    let first = request(&brief);
    let twin = request(&brief);
    let rival = request(&other);
    carried(&first, false, false).await.0.unwrap();
    let record = std::fs::read(dest.join(".clank/spawn.json")).unwrap();
    carried(&twin, false, false).await.0.unwrap();
    assert_eq!(messages(&dest, "claude").len(), 1, "briefed once");
    assert_eq!(
        std::fs::read(dest.join(".clank/spawn.json")).unwrap(),
        record,
        "the twin resumed the first's record"
    );
    let (result, seen) = carried(&rival, false, false).await;
    let err = format!("{:#}", result.unwrap_err());
    assert!(err.contains("taken by a different spawn"), "{err}");
    assert!(seen.order.is_empty());
    assert_eq!(
        std::fs::read(dest.join(".clank/spawn.json")).unwrap(),
        record
    );
    assert_eq!(messages(&dest, "claude").len(), 1);

    let late = world.root.path().join("late");
    let spawn = prepare(
        &args(&[
            late.to_str().unwrap(),
            "--tool",
            "claude",
            "--brief",
            brief.to_str().unwrap(),
        ]),
        &world.boss(),
        |_| Ok(ident()),
    )
    .unwrap();
    std::fs::create_dir(&late).unwrap();
    std::fs::write(late.join("mine.txt"), "keep").unwrap();
    let err = format!("{:#}", carried(&spawn, false, false).await.0.unwrap_err());
    assert!(
        err.contains("was filled after this spawn was checked"),
        "{err}"
    );
    let left: Vec<_> = std::fs::read_dir(&late)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["mine.txt"], "nothing of the spawn is left there");
}

/// A spawn waits for the lock another holds on its destination before it
/// reads the record there, so a run in flight is never read half made.
#[test]
fn a_claim_waits_for_the_lock_another_holds() {
    let world = World::new();
    let brief = world.input("brief.md", "Research.\n");
    let dest = world.dest();
    let spawn = prepare(
        &args(&[
            dest.to_str().unwrap(),
            "--tool",
            "claude",
            "--brief",
            brief.to_str().unwrap(),
        ]),
        &world.boss(),
        |_| Ok(ident()),
    )
    .unwrap();
    std::fs::create_dir_all(dest.join(".clank")).unwrap();
    let held = crate::agent_store::exclusive_lock(&dest.join(".clank/spawn.lock")).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        s.spawn(|| tx.send(claim(&spawn).map(|(_, r)| r.brief)).unwrap());
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(300))
                .is_err(),
            "claimed while another held the lock"
        );
        drop(held);
        let brief = rx.recv().unwrap().unwrap();
        assert_eq!(load_record(&dest).unwrap().unwrap().brief, brief);
    });
}

/// A spawn that opens its team asks for the master's first start before
/// the opening, so a pane that never launches it fails that start, named
/// as such, rather than leaving its attendant waiting; one left unopened
/// asks for nothing, and a rerun once the master is bound asks again for
/// nothing.
#[tokio::test]
async fn an_opened_spawn_asks_for_its_masters_start_before_opening() {
    let world = World::new();
    let seed = world.input("PROMPT.md", "the question\n");
    let brief = world.input("brief.md", "Work it out.\n");
    let dest = world.dest();
    let argv = [
        dest.to_str().unwrap(),
        "--tool",
        "claude",
        "--seed",
        seed.to_str().unwrap(),
        "--brief",
        brief.to_str().unwrap(),
    ];
    let spawn = prepare(&args(&argv), &world.boss(), |_| Ok(ident())).unwrap();
    carried(&spawn, false, false).await.0.unwrap();
    let master = label_of("claude");
    assert!(
        crate::agent_store::start_attempt(&dest, &master)
            .unwrap()
            .is_none()
    );

    carried(&spawn, true, false).await.0.unwrap();
    let asked = crate::agent_store::start_attempt(&dest, &master)
        .unwrap()
        .expect("asked for before the opening");
    assert_eq!(asked.process, None);
    let late = asked.window().unwrap().1;
    let Some(crate::cli::start_check::Outcome::Failed(d)) =
        crate::cli::start_check::judge(&asked, late)
    else {
        panic!("a start never launched fails at its deadline")
    };
    assert_eq!(d.cause, crate::cli::start_check::Cause::NeverLaunched);

    crate::agent_store::bind_session_to_agent(
        &dest,
        &master,
        clank_core::Tool::Claude,
        &clank_core::SessionId::parse("742f6a04-f174-409a-ab01-419a16c5f372").unwrap(),
    )
    .unwrap();
    carried(&spawn, true, false).await.0.unwrap();
    assert_eq!(
        crate::agent_store::start_attempt(&dest, &master)
            .unwrap()
            .map(|a| a.id),
        Some(asked.id),
        "not asked for again"
    );
}
