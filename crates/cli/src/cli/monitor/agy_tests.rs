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
    waiting_in(repo, author, SESSION, custody, clients).await
}

/// A background `clank wait` run by agy session `session`, attaching as
/// [`waiting`] does.
async fn waiting_in(
    repo: &std::path::Path,
    author: &AgentLabel,
    session: &str,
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
            drop(admit_into(repo, clients, client, None, sources, custody));
            drop(tend(repo, clients, None, sources, custody));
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

/// The session's background `clank wait`, run as the agent runs it: it
/// attaches to this monitor, whose admission presents what the agent is
/// owed and retires it, and prints the wake. What it printed.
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
    let waiter = tokio::time::timeout(
        Duration::from_secs(30),
        crate::cli::wait::monitored(
            repo,
            author,
            &binding,
            &mut replacing,
            |who| {
                let stream = ours.lock().unwrap().take();
                let repo = repo.to_path_buf();
                async move {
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
            },
            crate::cli::monitor::outage::scripted::Scripted::default(),
        ),
    );
    let monitor = async {
        let client = admit(theirs, repo).await.unwrap().client();
        let mut waiters = Vec::new();
        let leaving = in_sources(&mut Default::default(), &mut Vec::new(), |sources| {
            in_turns(custody, |custody| {
                admit_into(repo, &mut waiters, client, Some(state), sources, custody)
            })
        });
        assert!(
            waiters.is_empty(),
            "answered on admission, it is nobody's waiter"
        );
        for writer in leaving {
            writer.await.unwrap();
        }
    };
    let (woke, ()) = tokio::join!(waiter, monitor);
    let (items, cwd) = woke.expect("the wait is answered").unwrap();
    let mut printed = Vec::new();
    crate::cli::wait::deliver_wake(
        repo,
        author,
        &binding,
        &items,
        false,
        cwd.as_deref(),
        &mut printed,
    )
    .unwrap();
    String::from_utf8(printed).unwrap()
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
