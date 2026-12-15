use super::*;
use crate::cli::monitor::fixtures::*;
use crate::cli::turn_child::tests::{SESSION, repo_with};
use clank_core::{SessionId, Tool};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

/// The command `clank setup` installs for agy, as agy runs it.
fn agy_args() -> crate::cli::StopHookArgs {
    let crate::cli::command::Command::StopHook(args) =
        <crate::cli::command::Cli as clap::Parser>::try_parse_from([
            "clank",
            "stop-hook",
            "--tool",
            "agy",
        ])
        .unwrap()
        .command
    else {
        panic!("stop-hook");
    };
    args
}

/// agy's recorded turn-end Stop, moved into `repo`'s bound session, after
/// `continued` Stop-hook continuations of its execution.
fn payload(repo: &std::path::Path, continued: u64) -> String {
    let mut v: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/../core/tests/fixtures/agy/stop_after_background_wake.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap(),
    )
    .unwrap();
    v["cwd"] = repo.to_string_lossy().into_owned().into();
    v["conversationId"] = SESSION.into();
    v["rootConversationId"] = SESSION.into();
    v["executionNum"] = continued.into();
    v.as_object_mut().unwrap().remove("transcriptPath");
    v.to_string()
}

/// The hook process agy runs: its stdin, its streams, and children that
/// reach the test's monitor in this process.
struct Hooked {
    stdin: String,
    spawner: super::grok_tests::InProcess,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    exit: Option<i32>,
}

impl crate::cli::stop_hook::Host for Hooked {
    fn now_ms(&self) -> u64 {
        crate::cli::turn_custody::now_ms()
    }
    fn input(&mut self) -> Result<String, String> {
        Ok(self.stdin.clone())
    }
    fn spawner(&self) -> &dyn crate::cli::stop_hook::Spawn {
        &self.spawner
    }
    fn streams(&mut self) -> (&mut dyn std::io::Write, &mut dyn std::io::Write) {
        (&mut self.stdout, &mut self.stderr)
    }
    fn exit(&mut self, code: i32) {
        self.exit = Some(code);
    }
    fn authority(&self) -> crate::upgrade::Authority {
        crate::upgrade::Authority::unwatched()
    }
    fn become_installed(&self, _: &std::path::Path) -> std::io::Error {
        panic!("a handoff never parks, so nothing is installed over it")
    }
}

/// What one agy Stop, `continued` times into its execution, writes back
/// to agy, and how long it took: the installed hook command fed agy's
/// payload, its child carrying the report to this monitor, which answers
/// it with `custody` and `clients` as they stand.
async fn agy_stop(
    repo: &std::path::Path,
    continued: u64,
    custody: &mut crate::cli::turn_custody::Turns,
    clients: &mut Vec<Client>,
) -> (String, String, Duration) {
    let (spawner, theirs) = super::grok_tests::InProcess::reaching();
    let mut host = Hooked {
        stdin: payload(repo, continued),
        spawner,
        stdout: Vec::new(),
        stderr: Vec::new(),
        exit: None,
    };
    let began = std::time::Instant::now();
    let hook = async {
        crate::cli::stop_hook::run(agy_args(), &mut host)
            .await
            .unwrap();
        began.elapsed()
    };
    let monitor = async {
        clients.push(admit(theirs, repo).await.unwrap().client());
        let leaving = in_turns(custody, |custody| {
            serve_reports(
                repo,
                clients,
                None,
                None,
                &mut Reading::afresh(),
                &mut Sources::hosting(Default::default()),
                custody,
            )
        });
        for writer in leaving {
            writer.await.unwrap();
        }
    };
    let (took, ()) = tokio::join!(hook, monitor);
    assert_eq!(host.exit, Some(clank_core::HOOK_OK_EXIT));
    (
        String::from_utf8(host.stdout).unwrap(),
        String::from_utf8(host.stderr).unwrap(),
        took,
    )
}

/// agy's Stop continued with the request for its wait.
fn arm_wait() -> String {
    format!(
        "{}\n",
        clank_core::harness::agy::decision(clank_core::harness::agy::ARM_WAIT)
    )
}

/// The session's background `clank wait`, registered with the monitor as
/// the wait's own attach registers it.
async fn waiting(
    repo: &std::path::Path,
    author: &AgentLabel,
    custody: &mut crate::cli::turn_custody::Turns,
    clients: &mut Vec<Client>,
) -> tokio::io::BufReader<tokio::net::UnixStream> {
    waiting_in(repo, author, SESSION, None, custody, clients).await
}

/// A background `clank wait` run by agy session `session`, attaching as
/// [`waiting`] does, and presented to on admission against `state` when
/// the monitor has folded one.
async fn waiting_in(
    repo: &std::path::Path,
    author: &AgentLabel,
    session: &str,
    state: Option<&crate::repo_state::RepoState>,
    custody: &mut crate::cli::turn_custody::Turns,
    clients: &mut Vec<Client>,
) -> tokio::io::BufReader<tokio::net::UnixStream> {
    let (server, mut peer) = tokio::net::UnixStream::pair().unwrap();
    let hello = Hello {
        proto: PROTO,
        build: None,
        repo: repo.to_string_lossy().into(),
        who: Who::Agent {
            author: author.to_string(),
            holder: Some(Holder {
                tool: Tool::Agy,
                session: session.into(),
            }),
            has_cli_sources: false,
            turn_end: None,
            automatic: true,
        },
    };
    peer.write_all(format!("{}\n", serde_json::to_string(&hello).unwrap()).as_bytes())
        .await
        .unwrap();
    let client = admit(server, repo).await.unwrap().client();
    let mut peer = tokio::io::BufReader::new(peer);
    let mut welcome = String::new();
    peer.read_line(&mut welcome).await.unwrap();
    in_sources(&mut Default::default(), &mut Vec::new(), |sources| {
        in_turns(custody, |custody| {
            drop(admit_into(repo, clients, client, state, sources, custody));
            drop(tend(repo, clients, state, sources, custody));
        });
    });
    peer
}

/// Well inside the handoff's budget: an answer this quick is the monitor's
/// verdict, never the hook's own at its deadline.
const AT_ONCE: Duration = Duration::from_secs(5);

/// The Stop hook never parks for agy: each Stop is answered at once by the
/// monitor's own registration of the session's wait. With none it asks
/// for one, and the continuation of the turn it asked is silent while the
/// wait may still be registering; a registered wait carries the next wake,
/// so its Stop is silent too; once that wait exits, the next Stop asks
/// again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agy_stop_is_answered_at_once_by_the_monitor_s_registration() {
    let (dir, author) = repo_with(Tool::Agy, false);
    let repo = dunce::canonicalize(dir.path()).unwrap();
    let mut custody = crate::cli::turn_custody::Turns::new(repo.clone());
    let mut clients = Vec::new();
    let (out, err, took) = agy_stop(&repo, 0, &mut custody, &mut clients).await;
    assert_eq!(
        (out, err),
        (arm_wait(), String::new()),
        "no wait registered"
    );
    assert!(took < AT_ONCE, "{took:?}");
    let (out, err, took) = agy_stop(&repo, 1, &mut custody, &mut clients).await;
    assert_eq!(
        (out, err),
        (String::new(), String::new()),
        "the asked turn's continuation, its wait not yet registered"
    );
    assert!(took < AT_ONCE, "{took:?}");

    let wait = waiting(&repo, &author, &mut custody, &mut clients).await;
    let (out, err, took) = agy_stop(&repo, 0, &mut custody, &mut clients).await;
    assert_eq!(
        (out, err),
        (String::new(), String::new()),
        "the registered wait carries the next wake"
    );
    assert!(took < AT_ONCE, "{took:?}");

    drop(wait);
    for c in &clients {
        tokio::time::timeout(Duration::from_secs(1), c.out.closed())
            .await
            .unwrap();
    }
    let (out, _, took) = agy_stop(&repo, 0, &mut custody, &mut clients).await;
    assert_eq!(
        out,
        arm_wait(),
        "the wait exited, so its registration is gone"
    );
    assert!(took < AT_ONCE, "{took:?}");
}

/// A wait run inside agy's sandbox cannot reach the monitor, so it never
/// registers, and its failure's own exit wakes agy in a fresh execution.
/// That Stop is answered silently, presenting nothing: the wait is not
/// asked for again on the wake its failure gave, so a wait that keeps
/// failing cannot keep the agent turning. A later Stop asks once more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_that_cannot_reach_the_monitor_is_asked_for_once_per_failure() {
    let (dir, author) = repo_with(Tool::Agy, true);
    let repo = dunce::canonicalize(dir.path()).unwrap();
    let mut custody = crate::cli::turn_custody::Turns::new(repo.clone());
    let mut clients = Vec::new();
    let (out, _, _) = agy_stop(&repo, 0, &mut custody, &mut clients).await;
    assert_eq!(out, arm_wait());
    let (out, err, took) = agy_stop(&repo, 0, &mut custody, &mut clients).await;
    assert_eq!(
        (out, err),
        (String::new(), String::new()),
        "the failed wait's own wake"
    );
    assert!(took < AT_ONCE, "{took:?}");
    assert!(
        !custody.presenting(&author),
        "a failed wait presents nothing"
    );
    let (out, _, _) = agy_stop(&repo, 0, &mut custody, &mut clients).await;
    assert_eq!(out, arm_wait(), "the Stop after that asks again");
}

/// A wait's attempt to reach this test's monitor over `stream`, which a
/// first attempt spends.
async fn over(
    stream: Option<std::os::unix::net::UnixStream>,
    repo: std::path::PathBuf,
    who: Who,
) -> Attempt {
    let Some(stream) = stream else {
        return Attempt::Unproven("its monitor is spent".into());
    };
    tokio::task::spawn_blocking(move || {
        settled(greet_at(
            "test-socket",
            &repo,
            who,
            std::time::Instant::now() + ATTACH_BUDGET,
            move |_, _| stream.try_clone(),
        ))
        .unwrap_or_else(Attempt::Unproven)
    })
    .await
    .unwrap()
}

/// The session's background `clank wait`, run as the agent runs it: it
/// attaches to this monitor, whose admission hands it what the agent is
/// owed, prints the wake and reports it delivered, and exits; the monitor
/// settles that result as the connection ends. What it printed.
async fn a_wait_delivers(
    repo: &std::path::Path,
    author: &AgentLabel,
    custody: &mut crate::cli::turn_custody::Turns,
    state: &crate::repo_state::RepoState,
) -> String {
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    theirs.set_nonblocking(true).unwrap();
    let theirs = tokio::net::UnixStream::from_std(theirs).unwrap();
    let ours = std::sync::Mutex::new(Some(ours));
    let binding =
        crate::cli::wait::WaitBinding::automatic(Tool::Agy, SessionId::parse(SESSION).unwrap());
    let mut replacing = crate::upgrade::Replacing::never();
    let waiter = async {
        let woken = tokio::time::timeout(
            Duration::from_secs(30),
            crate::cli::wait::monitored(
                repo,
                author,
                &binding,
                &mut replacing,
                |who| over(ours.lock().unwrap().take(), repo.to_path_buf(), who),
                crate::cli::monitor::outage::scripted::Scripted::default(),
            ),
        )
        .await
        .expect("the wait is answered")
        .unwrap();
        let mut printed = Vec::new();
        woken
            .deliver(repo, author, &binding, false, &mut printed)
            .unwrap();
        String::from_utf8(printed).unwrap()
    };
    let monitor = async {
        let client = admit(theirs, repo).await.unwrap().client();
        let exited = client.out.clone();
        let mut waiters = Vec::new();
        let leaving = in_sources(&mut Default::default(), &mut Vec::new(), |sources| {
            in_turns(custody, |custody| {
                admit_into(repo, &mut waiters, client, Some(state), sources, custody)
            })
        });
        assert!(
            waiters.iter().all(|c| registered_waiter(c).is_none()),
            "handed a wake on admission, it is nobody's waiter"
        );
        for writer in leaving {
            writer.await.unwrap();
        }
        tokio::time::timeout(Duration::from_secs(30), exited.closed())
            .await
            .expect("the wait answers and exits");
        drop(exited);
        let leaving = in_sources(&mut Default::default(), &mut Vec::new(), |sources| {
            in_turns(custody, |custody| {
                tend(repo, &mut waiters, Some(state), sources, custody)
            })
        });
        for writer in leaving {
            writer.await.unwrap();
        }
        assert!(waiters.is_empty(), "its end was settled");
    };
    let (printed, ()) = tokio::join!(waiter, monitor);
    printed
}

/// An agy agent is handed more than ten work items in a row with nobody
/// typing: each is printed by the background wait the Stop before it
/// asked for, whose exit is a fresh agy execution. Its Stop asks for the
/// next wait once, that request's continuation is the one continuation
/// the execution spends, and the cap of ten never comes near.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agy_agent_is_handed_more_than_ten_items_without_anyone_typing() {
    let (dir, author) = repo_with(Tool::Agy, true);
    let repo = dunce::canonicalize(dir.path()).unwrap();
    let state = folded(&repo).await.unwrap();
    let mut custody = crate::cli::turn_custody::Turns::new(repo.clone());
    let mut clients = Vec::new();
    for item in 0..=clank_core::harness::agy::MAX_CONTINUATIONS + 1 {
        let (out, _, took) = agy_stop(&repo, 0, &mut custody, &mut clients).await;
        assert_eq!(out, arm_wait(), "item {item}");
        assert!(took < AT_ONCE, "item {item}: {took:?}");
        let (out, _, _) = agy_stop(&repo, 1, &mut custody, &mut clients).await;
        assert_eq!(out, String::new(), "item {item}");
        let printed = a_wait_delivers(&repo, &author, &mut custody, &state).await;
        assert!(printed.contains("scheduled work"), "item {item}: {printed}");
    }
}

/// Work already owed when the agent arms its wait is delivered on its
/// admission: the wait prints it and exits within the turn that asked for
/// it, which agy folds into that continuation's own Stop (recorded in
/// stop_after_folded_wake.json), so that Stop finds no wait registered. That Stop
/// asks for the next wait rather than leave the agent with none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_that_delivers_before_the_asking_turn_ends_is_asked_for_again() {
    let (dir, author) = repo_with(Tool::Agy, true);
    let repo = dunce::canonicalize(dir.path()).unwrap();
    let state = folded(&repo).await.unwrap();
    let mut custody = crate::cli::turn_custody::Turns::new(repo.clone());
    let mut clients = Vec::new();
    let (out, _, _) = agy_stop(&repo, 0, &mut custody, &mut clients).await;
    assert_eq!(out, arm_wait());
    let printed = a_wait_delivers(&repo, &author, &mut custody, &state).await;
    assert!(printed.contains("scheduled work"), "{printed}");
    let (out, err, took) = agy_stop(&repo, 1, &mut custody, &mut clients).await;
    assert_eq!((out, err), (arm_wait(), String::new()));
    assert!(took < AT_ONCE, "{took:?}");
    let (out, _, _) = agy_stop(&repo, 2, &mut custody, &mut clients).await;
    assert_eq!(
        out,
        String::new(),
        "the new ask's wait may still be registering"
    );
}

/// The same wait, answered on admission, when its exit wakes a fresh agy
/// execution rather than folding into the asking continuation (agy 1.5.30
/// does the first for an exit after that turn went idle): its Stop asks
/// again too, rather than taking the answered wait for one that never
/// registered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_answered_on_admission_is_asked_for_again_from_a_fresh_execution() {
    let (dir, author) = repo_with(Tool::Agy, true);
    let repo = dunce::canonicalize(dir.path()).unwrap();
    let state = folded(&repo).await.unwrap();
    let mut custody = crate::cli::turn_custody::Turns::new(repo.clone());
    let mut clients = Vec::new();
    let (out, _, _) = agy_stop(&repo, 0, &mut custody, &mut clients).await;
    assert_eq!(out, arm_wait());
    let printed = a_wait_delivers(&repo, &author, &mut custody, &state).await;
    assert!(printed.contains("scheduled work"), "{printed}");
    let (out, err, took) = agy_stop(&repo, 0, &mut custody, &mut clients).await;
    assert_eq!((out, err), (arm_wait(), String::new()));
    assert!(took < AT_ONCE, "{took:?}");
}

/// A wait from a session that no longer owns the agent is refused, so it
/// answers the ask for nobody: the asking turn's continuation still treats
/// its own wait as on the way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_wait_leaves_the_ask_outstanding() {
    let (dir, author) = repo_with(Tool::Agy, false);
    let repo = dunce::canonicalize(dir.path()).unwrap();
    let mut custody = crate::cli::turn_custody::Turns::new(repo.clone());
    let mut clients = Vec::new();
    let (out, _, _) = agy_stop(&repo, 0, &mut custody, &mut clients).await;
    assert_eq!(out, arm_wait());
    let mut stale = waiting_in(
        &repo,
        &author,
        "00000000-0000-4000-8000-000000000000",
        None,
        &mut custody,
        &mut clients,
    )
    .await;
    let mut refused = String::new();
    stale.read_line(&mut refused).await.unwrap();
    assert!(
        matches!(
            serde_json::from_str::<Note>(&refused).unwrap(),
            Note::Refused { .. }
        ),
        "{refused}"
    );
    let (out, err, _) = agy_stop(&repo, 1, &mut custody, &mut clients).await;
    assert_eq!(
        (out, err),
        (String::new(), String::new()),
        "the ask is still outstanding"
    );
}

/// Log one more owed timer event for `author`, beside the one
/// [`repo_with`] logs.
fn log_timer(repo: &std::path::Path, id: &str, due_at: u64, content: &str) {
    use crate::cli::github::log::{EventLog, Transport as Wal};
    let events = crate::agent_store::agents_root(repo).join("claude/events");
    let timer = clank_core::agent_config::TimerSource {
        interrupt: false,
        interrupt_message: None,
        name: "check".into(),
        repeat_every: None,
        due_at: "1970-01-01T00:01:40Z".into(),
        content: Some("scheduled work".into()),
    };
    EventLog::open(&events, &timer.source_key(None))
        .unwrap()
        .append_inbox(
            Wal::Timer,
            Some(id),
            None,
            Some(due_at),
            &WaitItem::TimerEvent {
                presentation: None,
                name: "check".into(),
                recurrence: None,
                id: id.into(),
                due_at,
                content: content.into(),
                selector: None,
            },
        )
        .unwrap();
}

/// A `clank run` of this very process, expected within `expect`.
fn attend_run(
    repo: &std::path::Path,
    author: &AgentLabel,
    expect: u64,
    custody: &mut crate::cli::turn_custody::Turns,
) {
    let pid = std::process::id() as i32;
    custody
        .attend(
            author,
            clank_core::turn_policy::AttendRequest::Run {
                session: SessionId::parse(SESSION).unwrap(),
                proof: crate::cli::turn_custody::shell_proof(
                    pid,
                    &crate::proc_identity::token_for(pid).expect("our own token"),
                ),
                desc: "defect-ag".into(),
                expect,
            },
            &crate::cli::turn_custody::Gathered::of(repo, author, None),
        )
        .unwrap();
}

/// The next note a wait is told.
async fn told(peer: &mut tokio::io::BufReader<tokio::net::UnixStream>) -> Note {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(10), peer.read_line(&mut line))
        .await
        .expect("the wait is told something")
        .unwrap();
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
}

/// The timer ids a wake hands over.
fn timer_ids(items: &[crate::cli::turn_wire::PresentedItem]) -> Vec<&str> {
    items
        .iter()
        .filter_map(|presented| match &presented.item {
            WaitItem::TimerEvent { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect()
}

/// An agy agent attending a `clank run` while it is owed work it already
/// received (a repeating item, as `master: continue` is while its gate
/// stays CONTINUE) keeps its background wait parked: the wait is handed
/// nothing, so it stays registered and each Stop is silent rather than
/// asking for another wait it would answer at once. New work still wakes
/// it, handed alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attending_agy_agent_s_wait_stays_parked_on_received_work() {
    let (dir, author) = repo_with(Tool::Agy, true);
    let repo = dunce::canonicalize(dir.path()).unwrap();
    let state = folded(&repo).await.unwrap();
    let mut custody = crate::cli::turn_custody::Turns::new(repo.clone());
    let mut clients = Vec::new();
    let printed = a_wait_delivers(&repo, &author, &mut custody, &state).await;
    assert!(printed.contains("scheduled work"), "{printed}");
    attend_run(&repo, &author, 600_000, &mut custody);
    let (out, _, _) = agy_stop(&repo, 0, &mut custody, &mut clients).await;
    assert_eq!(out, arm_wait(), "the wait that delivered has exited");

    let mut wait = waiting_in(
        &repo,
        &author,
        SESSION,
        Some(&state),
        &mut custody,
        &mut clients,
    )
    .await;
    assert_eq!(told(&mut wait).await, Note::Beat, "received work is quiet");
    for continued in [1, 0, 0] {
        let (out, err, _) = agy_stop(&repo, continued, &mut custody, &mut clients).await;
        assert_eq!(
            (out, err),
            (String::new(), String::new()),
            "the parked wait carries the next wake"
        );
    }

    log_timer(&repo, "timer/200", 200, "new work");
    let leaving = in_sources(&mut Default::default(), &mut Vec::new(), |sources| {
        in_turns(&mut custody, |custody| {
            present_to(
                &repo,
                &mut clients,
                &state,
                None,
                sources,
                &mut Reading::afresh(),
                Some(custody),
            )
        })
    });
    assert!(leaving.is_empty(), "kept until it answers");
    match told(&mut wait).await {
        Note::Presented {
            items, check_ins, ..
        } => {
            assert_eq!(timer_ids(&items), ["timer/200"], "{items:?}");
            assert_eq!(check_ins, []);
        }
        other => panic!("new work wakes the wait: {other:?}"),
    }
}

/// Clearing the attendance releases the work it quieted: the parked wait
/// is handed it again, as a parked Stop would be.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cleared_attendance_hands_the_agy_wait_its_received_work() {
    let (dir, author) = repo_with(Tool::Agy, true);
    let repo = dunce::canonicalize(dir.path()).unwrap();
    let state = folded(&repo).await.unwrap();
    let mut custody = crate::cli::turn_custody::Turns::new(repo.clone());
    let mut clients = Vec::new();
    a_wait_delivers(&repo, &author, &mut custody, &state).await;
    attend_run(&repo, &author, 600_000, &mut custody);
    let mut wait = waiting_in(
        &repo,
        &author,
        SESSION,
        Some(&state),
        &mut custody,
        &mut clients,
    )
    .await;
    assert_eq!(told(&mut wait).await, Note::Beat);

    custody
        .attend(
            &author,
            clank_core::turn_policy::AttendRequest::Clear {
                session: SessionId::parse(SESSION).unwrap(),
                which: clank_core::turn_policy::Clearing::All,
            },
            &crate::cli::turn_custody::Gathered::of(&repo, &author, None),
        )
        .unwrap();
    let _ = in_sources(&mut Default::default(), &mut Vec::new(), |sources| {
        in_turns(&mut custody, |custody| {
            present_to(
                &repo,
                &mut clients,
                &state,
                None,
                sources,
                &mut Reading::afresh(),
                Some(custody),
            )
        })
    });
    match told(&mut wait).await {
        Note::Presented { items, .. } => assert_eq!(timer_ids(&items), ["timer/100"]),
        other => panic!("the released work wakes the wait: {other:?}"),
    }
}

/// An attendance's expectation passing is a wake its parked wait carries:
/// the check-in is handed to the wait, a wait that exits without
/// reporting what it printed, or that claims a whole delivery a wait
/// cannot make, leaves it owed to the next one, and once one reports
/// printing it, it is spent and no carrier is handed it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agy_wait_carries_a_due_check_in_once() {
    use crate::cli::turn_wire::TurnResult;
    let (dir, author) = repo_with(Tool::Agy, false);
    let repo = dunce::canonicalize(dir.path()).unwrap();
    let state = folded(&repo).await.unwrap();
    let mut custody = crate::cli::turn_custody::Turns::new(repo.clone());
    let mut clients = Vec::new();
    attend_run(&repo, &author, 1, &mut custody);
    std::thread::sleep(Duration::from_millis(5));

    let checked_in = |note: Note| match note {
        Note::Presented {
            presentation,
            items,
            check_ins,
            ..
        } => {
            assert!(items.is_empty(), "{items:?}");
            let notices = crate::cli::wake_render::check_in_text(&check_ins);
            assert!(
                notices.starts_with("Check-in: run \"defect-ag\""),
                "{notices}"
            );
            presentation
        }
        other => panic!("the check-in wakes the wait: {other:?}"),
    };
    let settle = |custody: &mut crate::cli::turn_custody::Turns, clients: &mut Vec<Client>| {
        let _ = in_sources(&mut Default::default(), &mut Vec::new(), |sources| {
            in_turns(custody, |custody| {
                tend(&repo, clients, Some(&state), sources, custody)
            })
        });
    };
    let ended = |clients: &[Client]| clients.iter().map(|c| c.out.clone()).collect::<Vec<_>>();

    let mut failed = waiting_in(
        &repo,
        &author,
        SESSION,
        Some(&state),
        &mut custody,
        &mut clients,
    )
    .await;
    checked_in(told(&mut failed).await);
    let closing = ended(&clients);
    drop(failed);
    for out in closing {
        tokio::time::timeout(Duration::from_secs(5), out.closed())
            .await
            .unwrap();
    }
    settle(&mut custody, &mut clients);
    assert!(!custody.presenting(&author), "its presentation failed");

    let mut whole = waiting_in(
        &repo,
        &author,
        SESSION,
        Some(&state),
        &mut custody,
        &mut clients,
    )
    .await;
    let presentation = checked_in(told(&mut whole).await);
    let conn = clients
        .last()
        .expect("the wait holds its presentation")
        .conn;
    let g = crate::cli::turn_custody::Gathered::of(&repo, &author, None);
    assert!(
        custody
            .result(
                &author,
                conn,
                TurnResult::Delivered {
                    presentation: presentation.clone()
                },
                &g
            )
            .is_err(),
        "a hook's result never settles what a wait carries"
    );
    let closing = ended(&clients);
    whole
        .get_mut()
        .write_all(
            format!(
                "{}\n",
                serde_json::to_string(&TurnResult::Delivered { presentation }).unwrap()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    drop(whole);
    for out in closing {
        tokio::time::timeout(Duration::from_secs(5), out.closed())
            .await
            .unwrap();
    }
    settle(&mut custody, &mut clients);
    assert!(!custody.presenting(&author), "its presentation failed");
    let g = crate::cli::turn_custody::Gathered::of(&repo, &author, None);
    assert_eq!(
        custody.projection(&author, &g).attended[0]
            .check_in
            .as_deref(),
        Some("check-in due"),
        "a wait's whole delivery credits nothing"
    );

    let mut delivered = waiting_in(
        &repo,
        &author,
        SESSION,
        Some(&state),
        &mut custody,
        &mut clients,
    )
    .await;
    let note = told(&mut delivered).await;
    checked_in(note.clone());
    let closing = ended(&clients);
    delivered
        .get_mut()
        .write_all(printed_whole(&note).as_bytes())
        .await
        .unwrap();
    drop(delivered);
    for out in closing {
        tokio::time::timeout(Duration::from_secs(5), out.closed())
            .await
            .unwrap();
    }
    settle(&mut custody, &mut clients);
    let g = crate::cli::turn_custody::Gathered::of(&repo, &author, None);
    assert_eq!(
        custody.projection(&author, &g).attended[0]
            .check_in
            .as_deref(),
        Some("checked in")
    );

    let mut next = waiting_in(
        &repo,
        &author,
        SESSION,
        Some(&state),
        &mut custody,
        &mut clients,
    )
    .await;
    assert_eq!(told(&mut next).await, Note::Beat, "spent once delivered");
    let (out, err, _) = agy_stop(&repo, 0, &mut custody, &mut clients).await;
    assert_eq!(
        (out, err),
        (String::new(), String::new()),
        "nor is the Stop handed it"
    );
}

/// Two items that each fit agy's wake but not together: the wait prints
/// the first and leaves the second, and reports only what it printed, so
/// the attendance that quiets received work does not quiet the one the
/// agent never saw. The next wait is handed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_an_agy_wake_left_out_is_handed_to_the_next_wait() {
    let limit = clank_core::harness::agy::WAKE_OUTPUT_LIMIT;
    let (dir, author) = repo_with(Tool::Agy, true);
    let repo = dunce::canonicalize(dir.path()).unwrap();
    let (fits, left) = ("x".repeat(limit / 2), "y".repeat(limit / 2));
    log_timer(&repo, "timer/200", 200, &fits);
    log_timer(&repo, "timer/300", 300, &left);
    let state = folded(&repo).await.unwrap();
    let mut custody = crate::cli::turn_custody::Turns::new(repo.clone());
    let mut clients = Vec::new();
    attend_run(&repo, &author, 600_000, &mut custody);

    let printed = a_wait_delivers(&repo, &author, &mut custody, &state).await;
    assert!(printed.len() <= limit, "{}", printed.len());
    assert!(printed.contains(&fits) && !printed.contains(&left));

    let mut next = waiting_in(
        &repo,
        &author,
        SESSION,
        Some(&state),
        &mut custody,
        &mut clients,
    )
    .await;
    match told(&mut next).await {
        Note::Presented { items, .. } => assert_eq!(timer_ids(&items), ["timer/300"]),
        other => panic!("the work left out is still unreceived: {other:?}"),
    }
}

/// Check-ins too many for agy's wake: the wait prints those that fit and
/// spends only those, and the next wait is handed the rest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check_ins_an_agy_wake_left_out_are_handed_to_the_next_wait() {
    let limit = clank_core::harness::agy::WAKE_OUTPUT_LIMIT;
    let (dir, author) = repo_with(Tool::Agy, false);
    let repo = dunce::canonicalize(dir.path()).unwrap();
    let state = folded(&repo).await.unwrap();
    let mut custody = crate::cli::turn_custody::Turns::new(repo.clone());
    let mut clients = Vec::new();
    let names = ["work-a", "work-b", "work-c"];
    for name in names {
        custody
            .attend(
                &author,
                clank_core::turn_policy::AttendRequest::Declare {
                    session: SessionId::parse(SESSION).unwrap(),
                    name: name.into(),
                    desc: Some(format!("{name} {}", "d".repeat(limit / 3))),
                    expect: 1,
                },
                &crate::cli::turn_custody::Gathered::of(&repo, &author, None),
            )
            .unwrap();
    }
    std::thread::sleep(Duration::from_millis(5));

    let printed = a_wait_delivers(&repo, &author, &mut custody, &state).await;
    assert!(printed.len() <= limit, "{}", printed.len());
    let shown: Vec<_> = names
        .iter()
        .filter(|name| printed.contains(&format!("{name} d")))
        .collect();
    assert_eq!(shown, [&"work-a", &"work-b"], "{printed}");

    let mut next = waiting_in(
        &repo,
        &author,
        SESSION,
        Some(&state),
        &mut custody,
        &mut clients,
    )
    .await;
    match told(&mut next).await {
        Note::Presented { check_ins, .. } => assert_eq!(
            check_ins
                .iter()
                .map(|l| l.name.as_str())
                .collect::<Vec<_>>(),
            ["work-c"]
        ),
        other => panic!("the check-in left out is still owed: {other:?}"),
    }
}

/// A manual wait in an agy session under auto mode, such as a
/// `--die-with-owner` one, says so, and is no carrier of the turn policy:
/// it stands beside the session's automatic wait, neither refused nor
/// superseding it, and is handed the items owed even while the attendance
/// keeps that automatic wait parked on them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_manual_agy_wait_is_handed_items_beside_its_automatic_one() {
    let (dir, author) = repo_with(Tool::Agy, true);
    let repo = dunce::canonicalize(dir.path()).unwrap();
    let state = folded(&repo).await.unwrap();
    let mut custody = crate::cli::turn_custody::Turns::new(repo.clone());
    let mut clients = Vec::new();
    a_wait_delivers(&repo, &author, &mut custody, &state).await;
    attend_run(&repo, &author, 600_000, &mut custody);
    let mut automatic = waiting_in(
        &repo,
        &author,
        SESSION,
        Some(&state),
        &mut custody,
        &mut clients,
    )
    .await;
    assert_eq!(told(&mut automatic).await, Note::Beat);

    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    theirs.set_nonblocking(true).unwrap();
    let theirs = tokio::net::UnixStream::from_std(theirs).unwrap();
    let ours = std::sync::Mutex::new(Some(ours));
    let binding =
        crate::cli::wait::WaitBinding::manual(Tool::Agy, SessionId::parse(SESSION).unwrap());
    let mut replacing = crate::upgrade::Replacing::never();
    let manual = tokio::time::timeout(
        Duration::from_secs(30),
        crate::cli::wait::monitored(
            &repo,
            &author,
            &binding,
            &mut replacing,
            |who| over(ours.lock().unwrap().take(), repo.clone(), who),
            crate::cli::monitor::outage::scripted::Scripted::default(),
        ),
    );
    let monitor = async {
        let client = admit(theirs, &repo).await.unwrap().client();
        let leaving = in_sources(&mut Default::default(), &mut Vec::new(), |sources| {
            in_turns(&mut custody, |custody| {
                admit_into(&repo, &mut clients, client, Some(&state), sources, custody)
            })
        });
        for writer in leaving {
            writer.await.unwrap();
        }
    };
    let (manual, ()) = tokio::join!(manual, monitor);
    let manual = manual.expect("the manual wait is answered").unwrap();
    assert_eq!(
        timer_ids(
            &manual
                .items
                .into_iter()
                .map(|item| crate::cli::turn_wire::PresentedItem {
                    identity: String::new(),
                    item,
                })
                .collect::<Vec<_>>()
        ),
        ["timer/100"]
    );

    log_timer(&repo, "timer/200", 200, "new work");
    let _ = in_sources(&mut Default::default(), &mut Vec::new(), |sources| {
        in_turns(&mut custody, |custody| {
            present_to(
                &repo,
                &mut clients,
                &state,
                None,
                sources,
                &mut Reading::afresh(),
                Some(custody),
            )
        })
    });
    match told(&mut automatic).await {
        Note::Presented { items, .. } => assert_eq!(timer_ids(&items), ["timer/200"]),
        other => panic!("the automatic wait still carries the next wake: {other:?}"),
    }
}

/// Work that stays owed is handed to every wake, so a check-in due beside
/// it must take its room first: once its attendance is past its deadline
/// nothing quiets that work, and fitted after it the check-in would be
/// left out of every wake. The wake prints the check-in and leaves the
/// work it crowds out unacknowledged, so the next wait is handed that work,
/// and the check-in, spent, is handed to no wait again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_due_check_in_is_not_crowded_out_of_an_agy_wake_by_owed_work() {
    let limit = clank_core::harness::agy::WAKE_OUTPUT_LIMIT;
    let (dir, author) = repo_with(Tool::Agy, true);
    let repo = dunce::canonicalize(dir.path()).unwrap();
    let work = "x".repeat(limit * 3 / 4);
    log_timer(&repo, "timer/200", 200, &work);
    let state = folded(&repo).await.unwrap();
    let mut custody = crate::cli::turn_custody::Turns::new(repo.clone());
    let mut clients = Vec::new();
    let desc = format!("long-work {}", "d".repeat(limit / 3));
    custody
        .attend(
            &author,
            clank_core::turn_policy::AttendRequest::Declare {
                session: SessionId::parse(SESSION).unwrap(),
                name: "long-work".into(),
                desc: Some(desc.clone()),
                expect: 1,
            },
            &crate::cli::turn_custody::Gathered::of(&repo, &author, None),
        )
        .unwrap();
    std::thread::sleep(Duration::from_millis(5));

    let printed = a_wait_delivers(&repo, &author, &mut custody, &state).await;
    assert!(printed.len() <= limit, "{}", printed.len());
    assert!(printed.contains(&desc), "the check-in is printed");
    assert!(!printed.contains(&work), "the work it crowds out is left");
    let g = crate::cli::turn_custody::Gathered::of(&repo, &author, None);
    assert_eq!(
        custody.projection(&author, &g).attended[0]
            .check_in
            .as_deref(),
        Some("checked in")
    );

    attend_run(&repo, &author, 600_000, &mut custody);
    let printed = a_wait_delivers(&repo, &author, &mut custody, &state).await;
    assert!(
        printed.contains(&work) && !printed.contains(&desc),
        "the work left out was never received, and the check-in is spent: {printed}"
    );

    let mut next = waiting_in(
        &repo,
        &author,
        SESSION,
        Some(&state),
        &mut custody,
        &mut clients,
    )
    .await;
    assert_eq!(
        told(&mut next).await,
        Note::Beat,
        "everything owed is received, and no check-in is due again"
    );
}
